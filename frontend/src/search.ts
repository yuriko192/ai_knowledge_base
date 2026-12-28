// The search dialog. HTMX sends the requests and fills in the results.

import htmx from "htmx.org";
import { flash, rememberSpot, spotOf } from "./flash";

const MODE_KEY = "ai_knowledge_search_mode";
const RETRY_MS = 2000;

export function initSearch(): void {
  const dialog = document.querySelector<HTMLDialogElement>("[data-search-dialog]");
  const form = dialog?.querySelector<HTMLFormElement>("[data-search-form]");
  const input = form?.querySelector<HTMLInputElement>("#search-query");
  const mode = form?.querySelector<HTMLSelectElement>("#search-mode");
  const results = dialog?.querySelector<HTMLElement>("#search-results");
  if (!dialog || !form || !input || !mode || !results) {
    return;
  }

  const mac = /Mac|iPhone|iPad/.test(navigator.platform);
  const label = document.querySelector("[data-search-shortcut]");
  if (label && mac) {
    label.textContent = "⌘K";
  }

  try {
    const saved = window.localStorage.getItem(MODE_KEY);
    if (saved && [...mode.options].some((option) => option.value === saved)) {
      mode.value = saved;
    }
  } catch {
    // Without storage the choice is not remembered.
  }
  mode.addEventListener("change", () => {
    try {
      window.localStorage.setItem(MODE_KEY, mode.value);
    } catch {
      // As above.
    }
  });

  const hits = (): HTMLElement[] => [...results.querySelectorAll<HTMLElement>("[data-search-hit]")];
  let selected = 0;

  const select = (index: number): void => {
    const list = hits();
    selected = Math.max(0, Math.min(index, list.length - 1));
    list.forEach((hit, at) => hit.classList.toggle("is-selected", at === selected));
    list[selected]?.scrollIntoView({ block: "nearest" });
  };

  const open = (): void => {
    if (!dialog.open) {
      dialog.showModal();
      // The documents may have changed since the dialog was closed.
      if (input.value) {
        htmx.trigger(form, "search-again");
      }
    }
    input.focus();
    input.select();
  };

  document.addEventListener("click", (event) => {
    if (event.target instanceof Element && event.target.closest("[data-search-open]")) {
      open();
    }
  });

  // Before the editor sees the key.
  document.addEventListener(
    "keydown",
    (event) => {
      const modifier = mac ? event.metaKey : event.ctrlKey;
      if (modifier && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "k") {
        event.preventDefault();
        event.stopPropagation();
        open();
      }
    },
    true,
  );

  dialog.addEventListener("click", (event) => {
    const target = event.target instanceof Element ? event.target : null;
    const hit = target?.closest<HTMLAnchorElement>("[data-search-hit]");
    // A click on the backdrop has the dialog itself as its target. A link to the page that is open
    // does not load it again, so the dialog has to close.
    if (target === dialog || hit) {
      dialog.close();
    }
    if (!hit) {
      return;
    }
    const newTab = event.metaKey || event.ctrlKey || event.shiftKey || event.altKey;
    if (newTab || hit.pathname !== window.location.pathname) {
      rememberSpot(hit, spotOf(hit));
      return;
    }
    event.preventDefault();
    const spot = spotOf(hit);
    if (hit.hash) {
      window.location.hash = hit.hash;
    }
    // After the dialog gave the focus back and the anchor was followed.
    window.setTimeout(() => flash(spot, hit.hash.slice(1)));
  });

  dialog.addEventListener("auxclick", (event) => {
    const hit = event.target instanceof Element ? event.target.closest<HTMLAnchorElement>("[data-search-hit]") : null;
    if (hit && event.button === 1) {
      rememberSpot(hit, spotOf(hit));
    }
  });

  dialog.addEventListener("keydown", (event) => {
    if (event.isComposing || event.target instanceof HTMLSelectElement) {
      return;
    }
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      select(selected + (event.key === "ArrowDown" ? 1 : -1));
      if (event.target !== input) {
        hits()[selected]?.focus();
      }
    } else if (event.key === "Enter" && event.target === input) {
      event.preventDefault();
      hits()[selected]?.click();
    }
  });

  form.addEventListener("submit", (event) => event.preventDefault());

  let retry: number | undefined;
  results.addEventListener("htmx:afterSwap", () => {
    select(0);
    window.clearTimeout(retry);
    if (results.querySelector("[data-search-retry]")) {
      const asked = input.value;
      retry = window.setTimeout(() => {
        if (dialog.open && input.value === asked) {
          htmx.trigger(form, "search-again");
        }
      }, RETRY_MS);
    }
  });
}
