import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { test } from "node:test";
import { drawDiagrams, keepOpen } from "../src/rendered";

/** Only the parts of an element that `rendered.ts` uses. */
class FakeElement {
  className = "";
  dataset: Record<string, string> = {};
  style: Record<string, string> = {};
  attributes: Record<string, string> = {};
  open = false;
  children: FakeElement[] = [];
  parent: FakeElement | null = null;
  #text = "";

  constructor(
    readonly tag: string,
    className = "",
    text = "",
  ) {
    this.className = className;
    this.#text = text;
  }

  get textContent(): string {
    return this.#text + this.children.map((child) => child.textContent).join("");
  }

  set textContent(text: string) {
    this.children = [];
    this.#text = text;
  }

  /** Knows only the drawings of the fake Mermaid below. */
  set innerHTML(html: string) {
    const [, id, role, maxWidth] = /^<svg id="(.*)" role="(.*)" max-width="(.*)">$/.exec(html)!;
    const svg = new FakeElement("svg");
    svg.attributes = { id, "aria-roledescription": role };
    svg.style = { maxWidth };
    this.replaceChildren(svg);
  }

  getAttribute(name: string): string | null {
    return this.attributes[name] ?? null;
  }

  replaceChildren(...children: FakeElement[]): void {
    this.children = [];
    this.#text = "";
    this.append(...children);
  }

  append(...children: FakeElement[]): void {
    for (const child of children) {
      child.parent = this;
      this.children.push(child);
    }
  }

  prepend(child: FakeElement): void {
    child.parent = this;
    this.children.unshift(child);
  }

  remove(): void {
    if (this.parent) {
      this.parent.children = this.parent.children.filter((child) => child !== this);
    }
  }

  querySelectorAll(selector: string): FakeElement[] {
    const direct = selector.startsWith(":scope > ");
    const [tag, name] = selector.replace(":scope > ", "").split(".");
    return this.children.flatMap((child) => [
      ...((!tag || child.tag === tag) && (!name || child.className === name) ? [child] : []),
      ...(direct ? [] : child.querySelectorAll(selector)),
    ]);
  }

  querySelector(selector: string): FakeElement | null {
    return this.querySelectorAll(selector)[0] ?? null;
  }
}

const rendered: string[] = [];
let online = false;

Object.assign(globalThis, {
  document: { createElement: (tag: string) => new FakeElement(tag) },
  fakeMermaid: {
    initialize: () => {},
    render: async (id: string, source: string) => {
      rendered.push(source);
      if (source.startsWith("bad")) {
        throw new Error(`Parse error in ${source}`);
      }
      const role = source.startsWith("gantt") ? "gantt" : "flowchart";
      return { svg: `<svg id="${id}" role="${role}" max-width="900px">` };
    },
  },
});

registerHooks({
  resolve: (specifier, context, next) => {
    if (!specifier.startsWith("/static/mermaid.js")) {
      return next(specifier, context);
    }
    if (!online) {
      throw new Error("offline");
    }
    return { url: "data:text/javascript,export default globalThis.fakeMermaid", shortCircuit: true };
  },
});

function page(...sources: string[]): FakeElement {
  const root = new FakeElement("div");
  for (const source of sources) {
    const box = new FakeElement("div", "cfm-mermaid");
    box.append(new FakeElement("pre", "", source));
    root.append(box);
  }
  return root;
}

const draw = (root: FakeElement): Promise<void> => drawDiagrams(root as unknown as ParentNode);

const ids = (root: FakeElement): (string | null)[] =>
  root.querySelectorAll("svg").map((svg) => svg.getAttribute("id"));

test("a diagram without Mermaid shows its source, and the next call tries again", async () => {
  const root = page("A");
  await draw(root);
  assert.equal(root.querySelector(".cfm-mermaid-error")?.textContent, "The diagram could not be drawn.");
  assert.equal(root.querySelector("pre")?.textContent, "A");

  online = true;
  await draw(root);
  assert.equal(root.querySelector(".cfm-mermaid-error"), null);
  assert.equal(ids(root).length, 1);
});

test("equal diagrams get their own drawing, and known ones are shown at once", async () => {
  const first = page("same", "same");
  await draw(first);
  const [one, two] = ids(first);
  assert.notEqual(one, two);
  assert.ok(one?.startsWith("mermaid-") && two?.startsWith("mermaid-"));

  rendered.length = 0;
  const second = page("same", "same");
  const done = draw(second);
  assert.deepEqual(ids(second), [one, two]);
  await done;
  assert.deepEqual(rendered, []);
});

test("a drawing that the page no longer shows is forgotten", async () => {
  await draw(page("old"));
  await draw(page("new"));
  rendered.length = 0;
  await draw(page("old", "new"));
  assert.deepEqual(rendered, ["old"]);
});

test("a diagram that is already drawn stays known", async () => {
  const root = page("kept");
  await draw(root);
  await draw(root);
  rendered.length = 0;
  await draw(page("kept"));
  assert.deepEqual(rendered, []);
});

test("an invalid diagram shows its error and source, and the others are drawn", async () => {
  const root = page("bad", "good");
  await draw(root);
  const [bad, good] = root.children;
  assert.equal(bad.querySelector(".cfm-mermaid-error")?.textContent, "Parse error in bad");
  assert.equal(bad.querySelector("pre")?.textContent, "bad");
  assert.equal(ids(good).length, 1);

  await draw(root);
  assert.equal(bad.querySelectorAll(".cfm-mermaid-error").length, 1);
});

test("a wide diagram keeps its size, except a Gantt chart", async () => {
  const root = page("wide", "gantt");
  await draw(root);
  const [wide, gantt] = root.querySelectorAll("svg");
  assert.deepEqual(wide.style, { width: "900px", maxWidth: "none" });
  assert.deepEqual(gantt.style, { maxWidth: "900px" });
});

function expands(...titles: string[]): FakeElement[] {
  return titles.map((title) => {
    const block = new FakeElement("details", "cfm-expand");
    block.append(new FakeElement("summary", "", title));
    return block;
  });
}

test("open expand blocks stay open by title and position", () => {
  const root = new FakeElement("div");
  root.append(...expands("a", "b", "a"));
  root.children[1].open = true;
  root.children[2].open = true;

  const next = expands("new", "a", "b", "b", "a");
  keepOpen(root as unknown as HTMLElement, () => root.replaceChildren(...next));
  assert.deepEqual(
    next.map((block) => block.open),
    [false, false, true, false, true],
  );
});
