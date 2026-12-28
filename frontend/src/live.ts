// Keeps an open page up to date: after a new revision, the page loads its own address again and
// replaces the parts that changed.

import { requireLogin } from "./auth/dialog";
import { keepOpen } from "./rendered";
import { LineStream } from "./stream";

const RELOAD_AGAIN_MS = 5000;

export function initLive(replaced: (part: HTMLElement) => void): void {
  const body = document.body;
  const revision = body.dataset.revision;
  // The editor has its own stream, and a browser allows few connections.
  if (!revision || document.querySelector("[data-editor-workspace]")) {
    return;
  }

  // The newest revision that the server reported, and the one that the page shows.
  let latest = revision;
  let shown = revision;
  let loading = false;
  // A part was left alone, and is looked at again once the user is done.
  let waiting = false;
  let again = false;
  let retryTimer: number | undefined;

  const part = (root: ParentNode, name: string): HTMLElement | null =>
    root.querySelector<HTMLElement>(`[data-live="${name}"]`);

  const changed = (next: Document, name: string): [HTMLElement, HTMLElement] | null => {
    const current = part(document, name);
    const incoming = part(next, name);
    return current && incoming && current.dataset.hash !== incoming.dataset.hash ? [current, incoming] : null;
  };

  const replace = (next: Document, name: string): boolean => {
    const found = changed(next, name);
    if (!found) {
      return false;
    }
    const [current, incoming] = found;
    // A copy, because `next` is read again afterwards.
    keepOpen(current, () => current.replaceChildren(...incoming.cloneNode(true).childNodes));
    current.dataset.hash = incoming.dataset.hash;
    replaced(current);
    return true;
  };

  /** The styles, scripts and parts of a page. */
  const layout = (root: Document): string =>
    [...root.querySelectorAll("link[rel=stylesheet], script[src], [data-live]")]
      .map((el) => el.getAttribute("href") ?? el.getAttribute("src") ?? el.getAttribute("data-live"))
      .join("\n");

  const sidebarInUse = (): boolean =>
    Boolean(part(document, "sidebar")?.querySelector(".is-dragging, .dropdown-menu:not([hidden])"));

  const dialogOpen = (): boolean =>
    Boolean(
      document.querySelector(
        "dialog[open]:not([data-search-dialog]), [data-modal]:not([hidden]), [data-move-modal]:not([hidden]), [data-inline-rename-form]:not([hidden])",
      ),
    );

  const formChanged = (root: HTMLElement): boolean =>
    [...root.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement>("input, select, textarea")].some(
      (field) => {
        if (field instanceof HTMLSelectElement) {
          const initial = [...field.options].findIndex((option) => option.defaultSelected);
          return field.selectedIndex !== Math.max(initial, 0);
        }
        if (field instanceof HTMLInputElement && (field.type === "checkbox" || field.type === "radio")) {
          return field.checked !== field.defaultChecked;
        }
        return field.type !== "hidden" && field.value !== field.defaultValue;
      },
    );

  const textSelected = (root: HTMLElement): boolean => {
    const selection = window.getSelection();
    return Boolean(selection && !selection.isCollapsed && selection.containsNode(root, true));
  };

  const hideBar = (): void => {
    document.querySelector("[data-live-bar]")?.remove();
  };

  const showBar = (message: string, action: HTMLElement): void => {
    hideBar();
    const bar = document.createElement("div");
    bar.className = "live-bar";
    bar.dataset.liveBar = "";
    bar.setAttribute("role", "status");
    const text = document.createElement("span");
    text.textContent = message;
    bar.append(text, action);
    part(document, "main")?.before(bar);
  };

  const showChanged = (): void => {
    const reload = document.createElement("button");
    reload.type = "button";
    reload.className = "btn btn-sm";
    reload.textContent = "Reload";
    reload.addEventListener("click", () => window.location.reload());
    showBar("This page has changed.", reload);
  };

  /** The content stays readable, with a link to what is left. */
  const showGone = (next: Document): void => {
    // "/projects/{id}/doc/{id}"
    const [, root, project, kind] = window.location.pathname.split("/");
    const link = document.createElement("a");
    const home = `/projects/${project}`;
    const hasProject = root === "projects" && Boolean(part(next, "sidebar")?.querySelector(`a[href="${home}"]`));
    link.href = hasProject ? home : "/";
    link.textContent = hasProject ? "Go to the project" : "Go to the dashboard";
    showBar(kind === "doc" ? "This document was deleted." : "This page no longer exists.", link);
  };

  const apply = (next: Document, gone: boolean): void => {
    waiting = false;
    replace(next, "counters");
    if (sidebarInUse()) {
      waiting = true;
    } else {
      replace(next, "sidebar");
    }
    if (gone) {
      showGone(next);
      return;
    }
    hideBar();
    if ("fixedContent" in body.dataset) {
      return;
    }
    const main = part(document, "main");
    if (!main) {
      return;
    }
    if (changed(next, "main")) {
      if (main.querySelector(".is-dragging")) {
        waiting = true;
        return;
      }
      if (dialogOpen() || formChanged(main) || textSelected(main)) {
        showChanged();
        return;
      }
      // Such as a document whose project was broken: the page of the error has no styles, scripts or
      // table of contents for it.
      if (layout(document) !== layout(next)) {
        window.location.reload();
        return;
      }
      replace(next, "main");
      replace(next, "toc");
      document.title = next.title;
    } else {
      replace(next, "toc");
    }
    if (dialogOpen()) {
      waiting ||= changed(next, "dialogs") !== null;
    } else {
      replace(next, "dialogs");
    }
  };

  const load = async (): Promise<boolean> => {
    try {
      const response = await fetch(window.location.href, {
        headers: { Accept: "text/html" },
        cache: "no-store",
        redirect: "manual",
      });
      // A page without a session redirects to the login.
      if (response.type === "opaqueredirect") {
        await requireLogin();
        return false;
      }
      if (!response.ok && response.status !== 404) {
        return false;
      }
      const next = new DOMParser().parseFromString(await response.text(), "text/html");
      apply(next, response.status === 404);
      return true;
    } catch {
      return false;
    }
  };

  /** Only one request runs at a time. */
  const refresh = async (): Promise<void> => {
    if (loading) {
      return;
    }
    loading = true;
    window.clearTimeout(retryTimer);
    while (!document.hidden && (shown !== latest || again)) {
      const target = latest;
      again = false;
      if (!(await load())) {
        retryTimer = window.setTimeout(() => void refresh(), RELOAD_AGAIN_MS);
        break;
      }
      shown = target;
    }
    loading = false;
  };

  const stream = new LineStream(() => `/api/events?${new URLSearchParams({ revision: shown })}`, {
    line: (line) => {
      latest = (JSON.parse(line) as { revision: string }).revision;
      void refresh();
    },
    response: (status) => {
      if (status === 200) {
        stream.succeeded();
      }
    },
    lost: () => {},
  });

  // The menu or drag that held a part back may just have ended.
  const retryWaiting = (): void => {
    window.setTimeout(() => {
      if (waiting && !sidebarInUse() && !dialogOpen()) {
        waiting = false;
        again = true;
        void refresh();
      }
    });
  };
  document.addEventListener("click", retryWaiting);
  document.addEventListener("keydown", retryWaiting);
  document.addEventListener("dragend", retryWaiting);

  document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
      stream.disconnect();
    } else {
      stream.connect();
      void refresh();
    }
  });

  stream.connect();
}
