import type htmx from "htmx.org";

declare global {
  /** Set by `app.js`. */
  var akFetch: ((url: string, init?: RequestInit) => Promise<Response>) | undefined;

  interface Window {
    htmx: typeof htmx;
  }
}

export {};
