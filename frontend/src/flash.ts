// Scrolls to the text that a search result refers to and highlights it for a moment.

import { reveal } from "./rendered";

const PENDING_KEY = "ai_knowledge_search_spot";
const HIGHLIGHT = "search-flash";
const SHOWN_MS = 2500;
const PENDING_MS = 30_000;
const WINDOW_CHARS = 150;
const BLOCKS = "p, li, td, th, h1, h2, h3, h4, h5, h6, pre, summary, dt, dd, blockquote";
const HEADINGS = "h1, h2, h3, h4, h5, h6";

export interface Spot {
  /** The words that the result marks, none for a result that was found by meaning only. */
  find: string[];
  /** The text around them, which tells equal words apart. */
  near: string;
}

interface Pending extends Spot {
  path: string;
  heading: string;
  at: number;
}

interface Match {
  block: Element;
  ranges: Range[];
  focus: Range;
  score: number;
  inSection: boolean;
}

export function spotOf(hit: Element): Spot {
  const snippet = hit.querySelector(".search-hit-snippet");
  const marks = [...(snippet?.querySelectorAll("mark") ?? [])].map((mark) => mark.textContent?.trim() ?? "");
  return { find: [...new Set(marks.filter(Boolean))], near: snippet?.textContent ?? "" };
}

/** Keeps the spot for the page that the link opens, which can also be in a new tab. */
export function rememberSpot(link: HTMLAnchorElement, spot: Spot): void {
  const pending: Pending = { ...spot, path: link.pathname, heading: link.hash.slice(1), at: Date.now() };
  try {
    window.localStorage.setItem(PENDING_KEY, JSON.stringify(pending));
  } catch {
    // Without storage the link still leads to the heading.
  }
}

function takeSpot(): Pending | null {
  try {
    const pending = JSON.parse(window.localStorage.getItem(PENDING_KEY) ?? "null") as Pending | null;
    if (pending?.path !== window.location.pathname) {
      return null;
    }
    window.localStorage.removeItem(PENDING_KEY);
    return Date.now() - pending.at < PENDING_MS ? pending : null;
  } catch {
    return null;
  }
}

function wordsOf(text: string): string[] {
  return [...new Set(text.toLowerCase().match(/[\p{L}\p{N}_]{2,}/gu) ?? [])];
}

/** The text of the document by block, because a match can span inline elements. */
function blocksOf(root: Element): Map<Element, Text[]> {
  const blocks = new Map<Element, Text[]>();
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
    const parent = node.parentElement;
    if (!parent || parent.closest("svg, script, style")) {
      continue;
    }
    const block = parent.closest(BLOCKS) ?? parent;
    const nodes = blocks.get(block);
    if (nodes) {
      nodes.push(node);
    } else {
      blocks.set(block, [node]);
    }
  }
  return blocks;
}

function rangeOf(nodes: Text[], start: number, end: number): Range {
  const range = document.createRange();
  let offset = 0;
  let started = false;
  for (const node of nodes) {
    const next = offset + node.length;
    if (!started && start < next) {
      range.setStart(node, start - offset);
      started = true;
    }
    if (started && end <= next) {
      range.setEnd(node, end - offset);
      break;
    }
    offset = next;
  }
  return range;
}

function find(root: Element, spot: Spot, heading: string): Match | null {
  const start = heading ? document.getElementById(heading)?.closest(HEADINGS) : null;
  const headings = [...root.querySelectorAll(HEADINGS)];
  const end = start ? headings[headings.indexOf(start) + 1] : headings[0];
  const follows = (a: Node, b: Node): boolean => Boolean(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
  const inSection = (block: Element): boolean =>
    (!start || block === start || follows(start, block)) && (!end || (block !== end && follows(block, end)));

  const context = wordsOf(spot.near);
  const scoreOf = (text: string): number => {
    const lower = text.toLowerCase();
    return context.filter((word) => lower.includes(word)).length;
  };
  const escaped = spot.find.map((word) => word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  const pattern = escaped.length ? new RegExp(escaped.join("|"), "giu") : null;

  let best: Match | null = null;
  for (const [block, nodes] of blocksOf(root)) {
    const text = nodes.map((node) => node.data).join("");
    const found = pattern ? [...text.matchAll(pattern)] : [];
    if (pattern ? found.length === 0 : text.trim() === "") {
      continue;
    }
    const ranges = found.map((match) => rangeOf(nodes, match.index, match.index + match[0].length));
    let focus = ranges[0] ?? rangeOf(nodes, 0, text.length);
    let score = pattern ? -1 : scoreOf(text);
    found.forEach((match, at) => {
      const around = scoreOf(text.slice(Math.max(0, match.index - WINDOW_CHARS), match.index + WINDOW_CHARS));
      if (around > score) {
        score = around;
        focus = ranges[at]!;
      }
    });
    const match = { block, ranges: ranges.length ? ranges : [focus], focus, score, inSection: inSection(block) };
    if (!best || match.score > best.score || (match.score === best.score && match.inSection && !best.inSection)) {
      best = match;
    }
  }
  return best;
}

let timer: number | undefined;

export function flash(spot: Spot, heading: string): void {
  const root = document.querySelector(".gfm-body");
  const match = root && find(root, spot, decodeURIComponent(heading));
  if (!match) {
    return;
  }
  reveal(match.block);
  match.focus.startContainer.parentElement?.scrollIntoView({ block: "nearest", behavior: "instant" });
  window.scrollBy({ top: match.focus.getBoundingClientRect().top - window.innerHeight / 3, behavior: "instant" });

  if (!("highlights" in CSS)) {
    return;
  }
  window.clearTimeout(timer);
  CSS.highlights.set(HIGHLIGHT, new Highlight(...match.ranges));
  timer = window.setTimeout(() => CSS.highlights.delete(HIGHLIGHT), SHOWN_MS);
}

/** `drawn` settles when the diagrams no longer move the text. */
export function initFlash(drawn: Promise<void>): void {
  const loaded = new Promise<void>((resolve) => {
    if (document.readyState === "complete") {
      resolve();
    } else {
      window.addEventListener("load", () => resolve(), { once: true });
    }
  });
  void Promise.all([drawn, loaded]).then(() => {
    const pending = takeSpot();
    if (pending) {
      // After the browser scrolled to the anchor of the address.
      window.setTimeout(() => flash(pending, pending.heading));
    }
  });
}
