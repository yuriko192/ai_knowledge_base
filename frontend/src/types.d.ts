import type htmx from "htmx.org";

declare global {
  /** Set by `app.js`. */
  var akFetch: ((url: string, init?: RequestInit) => Promise<Response>) | undefined;
  var akKeepOpen: ((root: HTMLElement, replace: () => void) => void) | undefined;
  var akDrawDiagrams: ((root: ParentNode) => Promise<void>) | undefined;

  interface Window {
    htmx: typeof htmx;
  }
}

export {};
