// What a rendered document needs in the browser.

import type mermaidApi from "mermaid";

const EXPAND = "details.cfm-expand";
// The text column of a document.
const TEXT_WIDTH = 760;

type Mermaid = typeof mermaidApi;
type Drawing = { svg: string } | { error: string };

// By source and number among equal diagrams, because the ids inside an SVG must be unique.
const drawings = new Map<string, Drawing>();
let loading: Promise<Mermaid> | null = null;
let failedLoads = 0;
let drawn = 0;
let turns = 0;

function loadMermaid(): Promise<Mermaid> {
  loading ??= (async () => {
    // In a variable, or the bundler puts the whole package into `app.js`. A browser can remember a
    // failed import, so another try needs another address.
    const address = `/static/mermaid.js${failedLoads ? `?retry=${failedLoads}` : ""}`;
    const { default: mermaid } = (await import(address)) as { default: Mermaid };
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      suppressErrorRendering: true,
      // Without it, a Gantt chart takes the width of the window and is then shrunk until its text is
      // unreadable.
      gantt: { useWidth: TEXT_WIDTH },
    });
    return mermaid;
  })().catch((error: unknown) => {
    failedLoads += 1;
    loading = null;
    throw error;
  });
  return loading;
}

function note(box: HTMLElement, text: string): void {
  box.querySelector(":scope > .cfm-mermaid-error")?.remove();
  const message = document.createElement("p");
  message.className = "cfm-mermaid-error";
  message.textContent = text;
  box.prepend(message);
}

function show(box: HTMLElement, drawing: Drawing): void {
  if ("error" in drawing) {
    note(box, drawing.error);
    return;
  }
  const holder = document.createElement("div");
  holder.className = "cfm-mermaid-drawing";
  holder.innerHTML = drawing.svg;
  const svg = holder.querySelector("svg");
  // Mermaid shrinks a wide diagram to the text, where it should scroll. A Gantt chart has no width
  // of its own.
  if (svg?.style.maxWidth && svg.getAttribute("aria-roledescription") !== "gantt") {
    svg.style.width = svg.style.maxWidth;
    svg.style.maxWidth = "none";
  }
  box.replaceChildren(holder);
}

/**
 * Draws the diagrams under `root`, which does not have to be on the page. Those that were drawn
 * before are shown before this returns.
 */
export async function drawDiagrams(root: ParentNode): Promise<void> {
  const turn = ++turns;
  const seen = new Map<string, number>();
  const used = new Set<string>();
  const missing: { box: HTMLElement; source: string; key: string }[] = [];
  for (const box of root.querySelectorAll<HTMLElement>(".cfm-mermaid")) {
    const source = box.querySelector(":scope > pre")?.textContent ?? box.dataset.source ?? "";
    const number = seen.get(source) ?? 0;
    seen.set(source, number + 1);
    const key = `${number} ${source}`;
    used.add(key);
    if (!box.querySelector(":scope > pre")) {
      continue;
    }
    box.dataset.source = source;
    const drawing = drawings.get(key);
    if (drawing) {
      show(box, drawing);
    } else {
      missing.push({ box, source, key });
    }
  }

  if (missing.length > 0) {
    try {
      const mermaid = await loadMermaid();
      for (const { box, source, key } of missing) {
        let drawing = drawings.get(key);
        if (!drawing) {
          try {
            drawing = { svg: (await mermaid.render(`mermaid-${++drawn}`, source)).svg };
          } catch (error) {
            drawing = { error: error instanceof Error ? error.message : String(error) };
          }
          drawings.set(key, drawing);
        }
        show(box, drawing);
      }
    } catch {
      for (const { box } of missing) {
        note(box, "The diagram could not be drawn.");
      }
    }
  }

  // An older call that ends late does not know what the page shows now.
  if (turn === turns) {
    for (const key of drawings.keys()) {
      if (!used.has(key)) {
        drawings.delete(key);
      }
    }
  }
}

/** By title and position among the blocks of the same title, so that added blocks move nothing. */
function expandKeys(root: ParentNode): [string, HTMLDetailsElement][] {
  const seen = new Map<string, number>();
  return [...root.querySelectorAll<HTMLDetailsElement>(EXPAND)].map((block) => {
    const title = block.querySelector("summary")?.textContent ?? "";
    const position = seen.get(title) ?? 0;
    seen.set(title, position + 1);
    return [`${position} ${title}`, block];
  });
}

/** Replaces content of `root` without closing the expand blocks that the user opened. */
export function keepOpen(root: HTMLElement, replace: () => void): void {
  const open = new Set(
    expandKeys(root)
      .filter(([, block]) => block.open)
      .map(([key]) => key),
  );
  replace();
  for (const [key, block] of expandKeys(root)) {
    if (open.has(key)) {
      block.open = true;
    }
  }
}

function target(hash: string): HTMLElement | null {
  try {
    return hash.length > 1 ? document.getElementById(decodeURIComponent(hash.slice(1))) : null;
  } catch {
    return null;
  }
}

/** Opens every closed expand block around the element. */
export function reveal(element: Element): boolean {
  let opened = false;
  for (let block = element.closest<HTMLDetailsElement>(EXPAND); block; block = block.parentElement?.closest(EXPAND) ?? null) {
    opened ||= !block.open;
    block.open = true;
  }
  return opened;
}

function jumpToAddress(): void {
  const element = target(window.location.hash);
  if (element && reveal(element)) {
    element.scrollIntoView();
  }
}

export function initJumps(): void {
  // Before the browser follows the link, so that it finds the place to scroll to.
  document.addEventListener(
    "click",
    (event: MouseEvent) => {
      const link = event.target instanceof Element ? event.target.closest<HTMLAnchorElement>("a[href]") : null;
      if (link && link.pathname === window.location.pathname && link.hash) {
        const element = target(link.hash);
        if (element) {
          reveal(element);
        }
      }
    },
    true,
  );
  window.addEventListener("hashchange", jumpToAddress);
  jumpToAddress();
}

/** The diagrams of a new page move what is below them, so an address with an anchor is followed again. */
export function initDiagrams(): Promise<void> {
  const user = new AbortController();
  for (const type of ["wheel", "touchstart", "pointerdown", "keydown"]) {
    window.addEventListener(type, () => user.abort(), { signal: user.signal, passive: true });
  }
  const hasDiagrams = document.querySelector(".cfm-mermaid") !== null;
  return drawDiagrams(document).then(() => {
    if (hasDiagrams && !user.signal.aborted) {
      target(window.location.hash)?.scrollIntoView();
    }
    user.abort();
  });
}
