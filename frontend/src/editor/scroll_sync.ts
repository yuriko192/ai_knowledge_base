import { commonmarkLanguage } from "@codemirror/lang-markdown";
import type { Text } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";

import { firstVisible } from "./frontmatter";

type Pane = "editor" | "preview";
type Point = Record<Pane, number>;

const HEADING = /^(ATX|Setext)Heading\d$/;

export interface ScrollSync {
  setEnabled(enabled: boolean): void;
  /** For changes that move content without a scroll, such as a new preview. */
  align(): void;
}

// A scroll does not change the text, so one parse serves many events.
const parsed = new WeakMap<Text, number[]>();

function headingPositions(doc: Text): number[] {
  let positions = parsed.get(doc);
  if (!positions) {
    const found: number[] = [];
    commonmarkLanguage.parser.parse(doc.toString()).iterate({
      enter: (node) => {
        if (HEADING.test(node.name)) {
          found.push(node.from);
        }
      },
    });
    parsed.set(doc, found);
    positions = found;
  }
  return positions;
}

function editorHeadings(view: EditorView): number[] {
  // The last line of frontmatter reads as a heading, and the preview does not show it.
  const body = firstVisible(view.state);
  return headingPositions(view.state.doc)
    .filter((position) => position >= body)
    .map((position) => view.lineBlockAt(position).top + view.documentPadding.top);
}

function previewHeadings(preview: HTMLElement): (number | null)[] {
  const origin = preview.getBoundingClientRect().top - preview.scrollTop;
  // A Markdown heading cannot be in a table, so those in a raw HTML table have no partner.
  return [...preview.querySelectorAll<HTMLElement>(":is(h1, h2, h3, h4, h5, h6):not(table *)")].map((heading) =>
    // Null inside a closed expand block.
    heading.getClientRects().length > 0 ? heading.getBoundingClientRect().top - origin : null,
  );
}

/** The places that both panes show, in rising order in both. */
function anchors(view: EditorView, preview: HTMLElement): Point[] {
  const end: Point = {
    editor: view.scrollDOM.scrollHeight - view.scrollDOM.clientHeight,
    preview: preview.scrollHeight - preview.clientHeight,
  };
  const points: Point[] = [{ editor: 0, preview: 0 }];
  const editor = editorHeadings(view);
  const rendered = previewHeadings(preview);
  // With unequal counts the pairs would be wrong, so only the two ends are used.
  if (editor.length === rendered.length) {
    editor.forEach((top, index) => {
      const other = rendered[index];
      const last = points[points.length - 1]!;
      if (other != null && top > last.editor && other > last.preview && top < end.editor && other < end.preview) {
        points.push({ editor: top, preview: other });
      }
    });
  }
  points.push(end);
  return points;
}

function translate(points: Point[], from: Pane, to: Pane, position: number): number {
  const next = points.findIndex((point, index) => index > 0 && point[from] >= position);
  const after = points[next < 0 ? points.length - 1 : next]!;
  const before = points[next < 0 ? points.length - 2 : next - 1]!;
  const span = after[from] - before[from];
  const ratio = span > 0 ? Math.min(1, Math.max(0, (position - before[from]) / span)) : 0;
  return before[to] + ratio * (after[to] - before[to]);
}

export function scrollSync(view: EditorView, preview: HTMLElement): ScrollSync {
  const panes: Record<Pane, HTMLElement> = { editor: view.scrollDOM, preview };
  // Only the pane in use leads. The other one scrolls too, and must not answer.
  let leader: Pane = "editor";
  let enabled = false;

  const align = (): void => {
    const follower: Pane = leader === "editor" ? "preview" : "editor";
    // A hidden pane has no height.
    if (!enabled || !panes.editor.clientHeight || !panes.preview.clientHeight) {
      return;
    }
    panes[follower].scrollTop = translate(anchors(view, preview), leader, follower, panes[leader].scrollTop);
  };

  for (const [name, element] of Object.entries(panes) as [Pane, HTMLElement][]) {
    for (const type of ["wheel", "touchstart", "pointerdown", "keydown"]) {
      element.addEventListener(
        type,
        () => {
          leader = name;
        },
        { passive: true },
      );
    }
    element.addEventListener(
      "scroll",
      () => {
        if (leader === name) {
          align();
        }
      },
      { passive: true },
    );
  }
  return {
    setEnabled: (next) => {
      enabled = next;
      align();
    },
    align,
  };
}
