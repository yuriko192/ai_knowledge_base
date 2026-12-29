import htmx from "htmx.org";

import { initLoginDialog } from "./auth/dialog";
import { signedFetch } from "./auth/fetch";
import { initHtmxSigning } from "./auth/htmx";
import { initAccountMenu } from "./auth/menu";
import { initFlash } from "./flash";
import { initLive } from "./live";
import { drawDiagrams, initDiagrams, initJumps, keepOpen } from "./rendered";
import { initSearch } from "./search";

window.htmx = htmx;
// Page scripts run after this file, and HTMX can send a request before `DOMContentLoaded` ends.
window.akFetch = signedFetch;
window.akKeepOpen = keepOpen;
window.akDrawDiagrams = drawDiagrams;
initHtmxSigning();

// The former name of the app, kept so that browsers keep their settings.
const SIDEBAR_COLLAPSED_KEY = "ai_knowledge_sidebar_collapsed";
const SIDEBAR_TREE_COLLAPSED_KEY = "ai_knowledge_sidebar_tree_collapsed";
const TOC_COLLAPSED_KEY = "ai_knowledge_toc_collapsed";
const PAGE_WIDTH_KEY = "ai_knowledge_page_width";
const OLLAMA_DISMISSED_KEY = "ai_knowledge_ollama_dismissed";

function getCollapsedTreeKeys(): Set<string> {
  try {
    const raw = window.localStorage.getItem(SIDEBAR_TREE_COLLAPSED_KEY);
    if (!raw) {
      return new Set();
    }
    const parsed = JSON.parse(raw);
    if (Array.isArray(parsed)) {
      return new Set(parsed.filter((item): item is string => typeof item === "string"));
    }
  } catch {
    // Ignore storage access or parse errors
  }
  return new Set();
}

function saveCollapsedTreeKeys(keys: Set<string>): void {
  try {
    window.localStorage.setItem(SIDEBAR_TREE_COLLAPSED_KEY, JSON.stringify([...keys]));
  } catch {
    // Ignore storage access errors
  }
}

function syncTreeInert(): void {
  document.querySelectorAll<HTMLElement>("[data-tree-panel]").forEach((panel) => {
    const isCollapsed = panel.classList.contains("is-collapsed");
    const hasActive = Boolean(panel.querySelector(".is-active"));
    panel.inert = isCollapsed && !hasActive;
  });
  document.querySelectorAll<HTMLElement>(".tree-item-slot").forEach((slot) => {
    const li = slot.parentElement;
    if (!li || li.querySelector(".is-active")) {
      slot.inert = false;
      return;
    }
    slot.inert = Boolean(li.closest("[data-tree-panel].is-collapsed"));
  });
}

function applyTreeNodeState(key: string, collapsed: boolean): void {
  const escaped = CSS.escape(key);
  document.querySelectorAll<HTMLButtonElement>(`[data-tree-toggle="${escaped}"]`).forEach((btn) => {
    btn.setAttribute("aria-expanded", collapsed ? "false" : "true");
  });
  document.querySelectorAll<HTMLElement>(`[data-tree-panel="${escaped}"]`).forEach((panel) => {
    panel.classList.toggle("is-collapsed", collapsed);
  });
  syncTreeInert();
}

/** Collapses the saved folders without an animation. */
function restoreTreeState(): void {
  const collapsedKeys = getCollapsedTreeKeys();
  document.querySelectorAll<HTMLButtonElement>("[data-tree-toggle]").forEach((btn) => {
    const key = btn.dataset.treeToggle;
    if (key && collapsedKeys.has(key)) {
      applyTreeNodeState(key, true);
    }
  });

  document.getElementById("tree-initial-state")?.remove();
  if (document.documentElement.classList.contains("tree-initializing")) {
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        document.documentElement.classList.remove("tree-initializing");
      });
    });
  }
}

function initTreeToggles(): void {
  restoreTreeState();

  document.addEventListener("click", (event: MouseEvent) => {
    const target = event.target as HTMLElement | null;
    const toggleBtn = target?.closest<HTMLButtonElement>("[data-tree-toggle]");
    if (!toggleBtn) {
      return;
    }
    const key = toggleBtn.dataset.treeToggle;
    if (!key) {
      return;
    }
    event.preventDefault();
    const isExpanded = toggleBtn.getAttribute("aria-expanded") !== "false";
    const nextCollapsed = isExpanded;
    const keys = getCollapsedTreeKeys();
    if (nextCollapsed) {
      keys.add(key);
    } else {
      keys.delete(key);
    }
    saveCollapsedTreeKeys(keys);
    applyTreeNodeState(key, nextCollapsed);
  });
}

let sidebarIconAngle = 0;

function saveSidebarCollapsed(collapsed: boolean): void {
  try {
    window.localStorage.setItem(SIDEBAR_COLLAPSED_KEY, collapsed ? "true" : "false");
  } catch {
    // Ignore storage access errors
  }
}

function updateSidebarToggleUI(collapsed: boolean, rotateIcon: boolean): void {
  const toggleBtn = document.querySelector<HTMLButtonElement>("[data-sidebar-toggle]");
  const sidebar = document.getElementById("workspace-sidebar");

  if (sidebar) {
    sidebar.inert = collapsed;
    sidebar.setAttribute("aria-hidden", collapsed ? "true" : "false");
  }

  if (!toggleBtn) {
    return;
  }

  const label = collapsed ? "Expand sidebar" : "Collapse sidebar";
  toggleBtn.setAttribute("aria-expanded", collapsed ? "false" : "true");
  toggleBtn.setAttribute("aria-label", label);
  toggleBtn.setAttribute("title", label);

  const icon = toggleBtn.querySelector<SVGElement>(".sidebar-toggle-icon");
  if (icon) {
    if (rotateIcon) {
      sidebarIconAngle += 180;
    }
    icon.style.transform = `rotate(${sidebarIconAngle}deg)`;
  }
}

function setSidebarCollapsed(collapsed: boolean): void {
  const isCurrentlyCollapsed = document.documentElement.classList.contains("sidebar-collapsed");
  if (isCurrentlyCollapsed === collapsed) {
    return;
  }

  if (collapsed) {
    closeAllMenus();
  }
  document.documentElement.classList.toggle("sidebar-collapsed", collapsed);
  saveSidebarCollapsed(collapsed);
  updateSidebarToggleUI(collapsed, true);
}

function updateTocToggleUI(toggleBtn: HTMLButtonElement, collapsed: boolean): void {
  const toc = document.getElementById("toc-sidebar");
  if (toc) {
    toc.inert = collapsed;
  }

  const label = collapsed ? "Expand table of contents" : "Collapse table of contents";
  toggleBtn.setAttribute("aria-expanded", collapsed ? "false" : "true");
  toggleBtn.setAttribute("aria-label", label);
  toggleBtn.setAttribute("title", label);
}

function initTocToggle(): void {
  const toggleBtn = document.querySelector<HTMLButtonElement>("[data-toc-toggle]");
  if (!toggleBtn) {
    return;
  }

  updateTocToggleUI(toggleBtn, document.documentElement.classList.contains("toc-collapsed"));
  toggleBtn.addEventListener("click", () => {
    const collapsed = document.documentElement.classList.toggle("toc-collapsed");
    try {
      window.localStorage.setItem(TOC_COLLAPSED_KEY, collapsed ? "true" : "false");
    } catch {
      // Ignore storage access errors
    }
    updateTocToggleUI(toggleBtn, collapsed);
  });
}

const PAGE_WIDTHS = ["default", "wide", "full"];

function pageWidthPixels(surface: HTMLElement, width: string): number {
  const style = getComputedStyle(surface);
  const available = surface.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
  if (width === "full") {
    return available;
  }
  return Math.min(parseFloat(style.getPropertyValue(`--cfm-width-${width}`)), available);
}

function setPageWidth(width: string): void {
  document.documentElement.dataset.pageWidth = width;
  try {
    window.localStorage.setItem(PAGE_WIDTH_KEY, width);
  } catch {
    // Ignore storage access errors
  }
}

function startPageResize(surface: HTMLElement): void {
  // The column is centered, so both edges move with the pointer.
  const box = surface.getBoundingClientRect();
  const center = box.left + box.width / 2;
  const stops = PAGE_WIDTHS.map((width) => ({ width, pixels: pageWidthPixels(surface, width) }));
  const guides = stops.flatMap(({ pixels }) =>
    [-1, 1].map((side) => {
      const guide = document.createElement("div");
      guide.className = "page-guide";
      guide.style.left = `calc(50% + ${side * (pixels / 2 + 12)}px)`;
      surface.append(guide);
      return guide;
    }),
  );

  const move = (event: PointerEvent): void => {
    const target = Math.abs(event.clientX - center) * 2;
    const nearest = stops.reduce((best, stop) =>
      Math.abs(stop.pixels - target) < Math.abs(best.pixels - target) ? stop : best,
    );
    setPageWidth(nearest.width);
  };
  const stop = (): void => {
    document.documentElement.classList.remove("is-resizing-page");
    guides.forEach((guide) => guide.remove());
    window.removeEventListener("pointermove", move);
    window.removeEventListener("pointerup", stop);
    window.removeEventListener("pointercancel", stop);
  };

  document.documentElement.classList.add("is-resizing-page");
  window.addEventListener("pointermove", move);
  window.addEventListener("pointerup", stop);
  window.addEventListener("pointercancel", stop);
}

// Listens on the document, because a live update replaces the handles.
function initPageWidth(): void {
  const handle = (event: Event): HTMLElement | null =>
    (event.target as Element).closest<HTMLElement>("[data-page-resizer]");

  document.addEventListener("pointerdown", (event) => {
    const surface = handle(event)?.parentElement;
    if (surface && event.button === 0) {
      event.preventDefault();
      startPageResize(surface);
    }
  });
  document.addEventListener("dblclick", (event) => {
    if (handle(event)) {
      setPageWidth("default");
    }
  });
  document.addEventListener("keydown", (event) => {
    const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
    if (!step || !handle(event)) {
      return;
    }
    event.preventDefault();
    const current = PAGE_WIDTHS.indexOf(document.documentElement.dataset.pageWidth ?? "default");
    const next = PAGE_WIDTHS[current + step];
    if (next) {
      setPageWidth(next);
    }
  });
}

// A jump to a file of a commit also opens it, if it was closed.
function initFileJump(root: ParentNode): void {
  root.querySelectorAll<HTMLAnchorElement>("[data-file-jump]").forEach((link) => {
    link.addEventListener("click", () => {
      const details = document.querySelector<HTMLDetailsElement>(`${link.hash} details`);
      if (details) {
        details.open = true;
      }
    });
  });
}

function initSidebarToggle(): void {
  const toggleBtn = document.querySelector<HTMLButtonElement>("[data-sidebar-toggle]");
  const initialCollapsed = document.documentElement.classList.contains("sidebar-collapsed");
  sidebarIconAngle = initialCollapsed ? 180 : 0;
  updateSidebarToggleUI(initialCollapsed, false);

  if (document.documentElement.classList.contains("sidebar-initializing")) {
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        document.documentElement.classList.remove("sidebar-initializing");
      });
    });
  }

  toggleBtn?.addEventListener("click", () => {
    const isCollapsed = document.documentElement.classList.contains("sidebar-collapsed");
    setSidebarCollapsed(!isCollapsed);
  });
}

function closeModal(modal: HTMLElement): void {
  modal.setAttribute("hidden", "");
  const errorBox = modal.querySelector<HTMLElement>("[data-form-error]");
  if (errorBox) {
    errorBox.textContent = "";
    errorBox.setAttribute("hidden", "");
  }
}

function initModalControls(): void {
  document.addEventListener("click", (event: MouseEvent) => {
    const target = event.target as HTMLElement | null;
    if (!target) {
      return;
    }

    const openTrigger = target.closest<HTMLElement>("[data-open-modal]");
    if (openTrigger) {
      const modalId = openTrigger.dataset.openModal;
      if (modalId) {
        const modal = document.getElementById(modalId);
        if (modal) {
          modal.removeAttribute("hidden");
          const errorBox = modal.querySelector<HTMLElement>("[data-form-error]");
          if (errorBox) {
            errorBox.textContent = "";
            errorBox.setAttribute("hidden", "");
          }
          const firstInput = modal.querySelector<HTMLElement>(
            "input:not([type='hidden']), textarea, select"
          );
          firstInput?.focus();
        }
      }
      return;
    }

    const closeTrigger = target.closest<HTMLElement>("[data-close-modal]");
    if (closeTrigger) {
      const modal = closeTrigger.closest<HTMLElement>("[data-modal]");
      if (modal) {
        closeModal(modal);
      }
      return;
    }

    if (target.matches("[data-modal]")) {
      closeModal(target);
    }
  });

  document.addEventListener("keydown", (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      document.querySelectorAll<HTMLElement>("[data-modal]:not([hidden])").forEach(closeModal);
    }
  });
}

function closeAllMenus(): void {
  document.querySelectorAll<HTMLElement>(".dropdown-menu:not([hidden])").forEach((menu) => {
    menu.setAttribute("hidden", "");
    const trigger = document.querySelector<HTMLButtonElement>(`[data-menu-toggle="${menu.id}"]`);
    trigger?.setAttribute("aria-expanded", "false");
  });
}

function initMenuControls(): void {
  document.addEventListener("click", (event: MouseEvent) => {
    const target = event.target as HTMLElement | null;
    if (!target) {
      return;
    }

    const menuTrigger = target.closest<HTMLButtonElement>("[data-menu-toggle]");
    if (menuTrigger) {
      const menuId = menuTrigger.dataset.menuToggle;
      if (menuId) {
        const menu = document.getElementById(menuId);
        if (menu) {
          const isOpen = !menu.hasAttribute("hidden");
          closeAllMenus();
          if (!isOpen) {
            menu.removeAttribute("hidden");
            menuTrigger.setAttribute("aria-expanded", "true");
          }
        }
      }
      return;
    }

    if (target.closest("[data-menu-close]")) {
      closeAllMenus();
      return;
    }

    if (!target.closest(".dropdown-menu")) {
      closeAllMenus();
    }
  });

  document.addEventListener("keydown", (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      closeAllMenus();
    }
  });
}

const TOAST_DURATION_MS = 8000;
const toasts = new Map<string, () => void>();

/** Shows an error that belongs to no form. A sticky toast stays until the user closes it. */
function showToast(message: string, sticky = false): void {
  const container = document.querySelector<HTMLElement>("[data-toasts]");
  if (!container) {
    return;
  }
  const restart = toasts.get(message);
  if (restart) {
    restart();
    return;
  }

  const toast = document.createElement("div");
  toast.className = "toast";
  const text = document.createElement("span");
  text.textContent = message;
  const close = document.createElement("button");
  close.type = "button";
  close.className = "toast-close";
  close.setAttribute("aria-label", "Close");
  close.textContent = "×";
  toast.append(text, close);

  let timer: number | undefined;
  let hovered = false;
  let focused = false;
  const remove = (): void => {
    window.clearTimeout(timer);
    toasts.delete(message);
    toast.remove();
  };
  const restartTimer = (): void => {
    window.clearTimeout(timer);
    if (!sticky && !hovered && !focused) {
      timer = window.setTimeout(remove, TOAST_DURATION_MS);
    }
  };
  close.addEventListener("click", remove);
  toast.addEventListener("pointerenter", () => {
    hovered = true;
    restartTimer();
  });
  toast.addEventListener("pointerleave", () => {
    hovered = false;
    restartTimer();
  });
  toast.addEventListener("focusin", () => {
    focused = true;
    restartTimer();
  });
  toast.addEventListener("focusout", () => {
    focused = false;
    restartTimer();
  });

  toasts.set(message, restartTimer);
  container.append(toast);
  restartTimer();
}

function findFormErrorBox(elt: HTMLElement | undefined): HTMLElement | null {
  return elt?.closest("form")?.querySelector<HTMLElement>("[data-form-error]") ?? null;
}

// The button whose confirm dialog is open, so its errors are shown in that dialog.
let confirmTrigger: HTMLElement | null = null;

function initConfirmDialog(): void {
  // `close` does not bubble. A live update can replace the dialog, so it is looked up each time.
  document.addEventListener(
    "close",
    () => {
      confirmTrigger = null;
    },
    true,
  );

  document.body.addEventListener("htmx:confirm", (event: Event) => {
    const { elt, question, issueRequest } = (
      event as CustomEvent<{ elt: HTMLElement; question?: string; issueRequest: (skip: boolean) => void }>
    ).detail;
    const title = elt.dataset.confirmTitle;
    const dialog = document.querySelector<HTMLDialogElement>("[data-confirm-dialog]");
    if (!dialog || !question || !title) {
      return;
    }
    const part = <T extends HTMLElement>(name: string): T => dialog.querySelector<T>(`[data-${name}]`)!;
    const accept = part<HTMLButtonElement>("confirm-accept");
    event.preventDefault();

    part("confirm-heading").textContent = title;
    part("confirm-message").textContent = question;
    part("form-error").hidden = true;
    accept.textContent = elt.dataset.confirmOk ?? "OK";
    accept.className = `btn ${"confirmDanger" in elt.dataset ? "btn-danger" : "btn-primary"}`;
    accept.disabled = false;
    accept.onclick = () => {
      accept.disabled = true;
      part("form-error").hidden = true;
      issueRequest(true);
    };
    confirmTrigger = elt;
    dialog.showModal();
  });
}

function findConfirmErrorBox(elt: HTMLElement | undefined): HTMLElement | null {
  if (!elt || elt !== confirmTrigger) {
    return null;
  }
  const dialog = document.querySelector<HTMLDialogElement>("[data-confirm-dialog][open]");
  const accept = dialog?.querySelector<HTMLButtonElement>("[data-confirm-accept]");
  if (accept) {
    accept.disabled = false;
  }
  return dialog?.querySelector<HTMLElement>("[data-form-error]") ?? null;
}

function showRequestError(elt: HTMLElement | undefined, message: string, code?: string): void {
  const box = findConfirmErrorBox(elt) ?? findFormErrorBox(elt);
  if (!box) {
    // It holds the backup path, and the banner may be gone.
    showToast(message, code === "ROLLBACK_FAILED");
    return;
  }
  box.textContent = message;
  if (code === "CONFLUENCE_AUTH") {
    const link = document.createElement("a");
    link.href = "/settings";
    link.textContent = "Open the settings";
    box.append(". ", link, ".");
  }
  box.removeAttribute("hidden");
  box.scrollIntoView({ block: "nearest" });
}

function readError(status: number, body: string): { message: string; code?: string } {
  const fallback = `Request failed (${status})`;
  try {
    const parsed = JSON.parse(body) as {
      error?: { code?: string; message?: string };
      message?: string;
    };
    return { message: parsed.error?.message ?? parsed.message ?? fallback, code: parsed.error?.code };
  } catch {
    return { message: body && body.length < 300 ? body : fallback };
  }
}

function initHtmxErrorFeedback(): void {
  document.body.addEventListener("htmx:responseError", (event: Event) => {
    const detail = (event as CustomEvent<{ elt?: HTMLElement; xhr?: XMLHttpRequest }>).detail;
    const xhr = detail?.xhr;
    if (!xhr) {
      return;
    }
    const { message, code } = readError(xhr.status, xhr.responseText);
    showRequestError(detail.elt, message, code);
  });

  document.body.addEventListener("htmx:sendError", (event: Event) => {
    const detail = (event as CustomEvent<{ elt?: HTMLElement }>).detail;
    showRequestError(detail?.elt, "Could not reach the server.");
  });

  document.body.addEventListener("htmx:beforeRequest", (event: Event) => {
    const elt = (event as CustomEvent<{ elt?: HTMLElement }>).detail?.elt;
    // Only a new submit clears the error. A delayed preview request must leave it.
    const box = elt instanceof HTMLFormElement ? findFormErrorBox(elt) : null;
    if (box) {
      box.textContent = "";
      box.setAttribute("hidden", "");
    }
  });
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

function formatRelative(diffSeconds: number): string {
  if (diffSeconds < 5) {
    return "just now";
  }
  if (diffSeconds < 60) {
    const s = Math.floor(diffSeconds);
    return `${s} ${s === 1 ? "second" : "seconds"} ago`;
  }
  const diffMinutes = Math.floor(diffSeconds / 60);
  if (diffMinutes < 60) {
    return `${diffMinutes} ${diffMinutes === 1 ? "minute" : "minutes"} ago`;
  }
  const diffHours = Math.floor(diffMinutes / 60);
  if (diffHours < 24) {
    return `${diffHours} ${diffHours === 1 ? "hour" : "hours"} ago`;
  }
  const diffDays = Math.floor(diffHours / 24);
  if (diffDays < 30) {
    return `${diffDays} ${diffDays === 1 ? "day" : "days"} ago`;
  }
  const diffMonths = Math.floor(diffDays / 30);
  if (diffMonths < 12) {
    return `${diffMonths} ${diffMonths === 1 ? "month" : "months"} ago`;
  }
  const diffYears = Math.floor(diffDays / 365);
  return `${diffYears} ${diffYears === 1 ? "year" : "years"} ago`;
}

function formatAbsolute(date: Date): string {
  const hours24 = date.getHours();
  const period = hours24 >= 12 ? "PM" : "AM";
  const hours12 = hours24 % 12 === 0 ? 12 : hours24 % 12;
  const hh = pad2(hours12);
  const mm = pad2(date.getMinutes());
  const dd = pad2(date.getDate());
  const mmm = MONTHS[date.getMonth()] ?? "";
  const yyyy = date.getFullYear();
  return `${hh}:${mm} ${period} ${dd} ${mmm} ${yyyy}`;
}

function updateRelativeTimestamps(root: ParentNode): void {
  const nowMs = Date.now();
  root.querySelectorAll<HTMLTimeElement>("time[data-relative-time]").forEach((el) => {
    const iso = el.getAttribute("datetime");
    if (!iso) {
      return;
    }
    const date = new Date(iso);
    if (Number.isNaN(date.getTime())) {
      return;
    }
    const diffSeconds = (nowMs - date.getTime()) / 1000;
    // An expiry. A smaller difference is only a clock that is a little wrong.
    if (diffSeconds < -60) {
      el.textContent = formatAbsolute(date);
      return;
    }
    el.textContent = `${formatRelative(diffSeconds)}, ${formatAbsolute(date)}`;
  });
}

function initClickableRows(): void {
  document.addEventListener("click", (event: MouseEvent) => {
    const target = event.target as HTMLElement | null;
    if (!target) {
      return;
    }

    if (target.closest("a, button, input, select, textarea, label, [data-order-handle]")) {
      return;
    }

    const selection = window.getSelection()?.toString();
    if (selection) {
      return;
    }

    const row = target.closest<HTMLElement>("[data-href]");
    const href = row?.dataset.href;
    if (!href) {
      return;
    }

    if (event.metaKey || event.ctrlKey) {
      window.open(href, "_blank", "noopener");
    } else {
      window.location.href = href;
    }
  });
}

let pendingOrderSave: Promise<void> = Promise.resolve();
// The order the server last accepted, and the newest one sent to it, by folder.
const savedOrders = new Map<string, string[]>();
const latestOrders = new Map<string, string[]>();

function orderPaths(list: HTMLElement): string[] {
  return [...list.querySelectorAll<HTMLElement>(":scope > [data-order-item]")].map(
    (item) => item.dataset.orderItem ?? ""
  );
}

/** The same folder can be shown in both the sidebar and the project page. */
function applyOrder(project: string, parent: string, paths: string[]): void {
  document.querySelectorAll<HTMLElement>("[data-order-list]").forEach((list) => {
    if (list.dataset.orderProject !== project || list.dataset.orderParent !== parent) {
      return;
    }
    const items = new Map(
      [...list.querySelectorAll<HTMLElement>(":scope > [data-order-item]")].map((item) => [
        item.dataset.orderItem ?? "",
        item,
      ])
    );
    paths.forEach((path) => {
      const item = items.get(path);
      if (item) {
        list.append(item);
      }
    });
  });
}

async function saveOrder(project: string, parent: string, paths: string[]): Promise<void> {
  const key = `${project}/${parent}`;
  let failure: string;
  try {
    // The list of projects itself belongs to no project.
    const url = project
      ? `/api/projects/${encodeURIComponent(project)}/order`
      : "/api/system/projects/order";
    const response = await signedFetch(url, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ parent, paths }),
      keepalive: true,
    });
    if (response.ok) {
      savedOrders.set(key, paths);
      return;
    }
    failure = readError(response.status, await response.text()).message;
  } catch {
    failure = "Could not reach the server.";
  }
  showToast(failure);
  // A later drag is still waiting to be saved, so its result decides what is shown.
  const previous = savedOrders.get(key);
  if (previous && latestOrders.get(key) === paths) {
    applyOrder(project, parent, previous);
  }
}

function commitOrder(source: HTMLElement, previous: string[]): void {
  const project = source.dataset.orderProject ?? "";
  const parent = source.dataset.orderParent ?? "";
  const key = `${project}/${parent}`;
  const paths = orderPaths(source);
  if (!savedOrders.has(key)) {
    savedOrders.set(key, previous);
  }
  latestOrders.set(key, paths);
  applyOrder(project, parent, paths);

  // Saves run one at a time so that a slow earlier request cannot overwrite a later order.
  pendingOrderSave = pendingOrderSave.then(() => saveOrder(project, parent, paths));
}

function dismissedOutages(): string[] {
  try {
    const parsed: unknown = JSON.parse(window.localStorage.getItem(OLLAMA_DISMISSED_KEY) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter((key): key is string => typeof key === "string") : [];
  } catch {
    return [];
  }
}

function hideDismissedBanner(): void {
  const banner = document.querySelector<HTMLElement>("[data-ollama-banner]");
  if (!banner) {
    return;
  }
  const dismissed = new Set(dismissedOutages());
  banner.hidden = (banner.dataset.ollamaBanner ?? "").split(" ").every((key) => dismissed.has(key));
}

function initOllamaBanner(): void {
  document.addEventListener("click", (event: MouseEvent) => {
    const button = event.target instanceof Element ? event.target.closest("[data-dismiss-ollama]") : null;
    const banner = button?.closest<HTMLElement>("[data-ollama-banner]");
    if (!banner) {
      return;
    }
    try {
      const keys = (banner.dataset.ollamaBanner ?? "").split(" ");
      window.localStorage.setItem(OLLAMA_DISMISSED_KEY, JSON.stringify(keys));
    } catch {
      // Without storage it stays hidden only on this page.
    }
    banner.hidden = true;
  });
  hideDismissedBanner();
}

/** A second breadcrumb once the title and the breadcrumb of the page are out of view. */
function initFloatingCrumbs(): void {
  const bar = document.querySelector<HTMLElement>("[data-floating-crumbs]");
  const main = bar?.closest<HTMLElement>(".main-content");
  // Only on project, subproject and document pages.
  if (!bar || !main || !/^\/projects\/[^/]+(\/(doc|subprojects)\/[^/]+)?\/?$/.test(window.location.pathname)) {
    return;
  }
  const update = (): void => {
    const crumbs = main.querySelector<HTMLElement>('[data-live="main"] .breadcrumbs');
    const title = main.querySelector<HTMLElement>(".page-header h1");
    const top = document.querySelector(".topbar")?.getBoundingClientRect().bottom ?? 0;
    const gone = (element: HTMLElement): boolean => element.getBoundingClientRect().bottom <= top;
    const show = crumbs !== null && title !== null && gone(crumbs) && gone(title);
    if (show && bar.innerHTML !== crumbs.innerHTML) {
      bar.replaceChildren(...[...crumbs.childNodes].map((node) => node.cloneNode(true)));
    }
    bar.hidden = !show;
  };
  window.addEventListener("scroll", update, { passive: true });
  window.addEventListener("resize", update);
  document.addEventListener("live:replaced", update);
  update();
}

/** Sets up a part that a live update has replaced. */
function initReplaced(part: HTMLElement): void {
  if (part.dataset.live === "sidebar") {
    document.documentElement.classList.add("tree-initializing");
    restoreTreeState();
  }
  if (part.dataset.live === "toc") {
    const toc = document.getElementById("toc-sidebar");
    if (toc) {
      toc.inert = document.documentElement.classList.contains("toc-collapsed");
    }
  }
  if (part.dataset.live === "main") {
    hideDismissedBanner();
    void drawDiagrams(part);
  }
  // The lists on the page are now the saved ones.
  savedOrders.clear();
  // htmx does not see new elements by itself.
  htmx.process(part);
  initInlineRename(part);
  initFileJump(part);
  updateRelativeTimestamps(part);
  document.dispatchEvent(new CustomEvent("live:replaced"));
}

interface MoveTarget {
  project: string;
  parent: string;
  path: string;
}

/** `null` where the dragged entry already is, and inside the folder that is dragged. */
function moveTarget(dragged: HTMLElement, element: HTMLElement): MoveTarget | null {
  const { dropProject: project, dropParent: parent = "", dropPath: path = "" } = element.dataset;
  const list = dragged.parentElement;
  if (!project || !list) {
    return null;
  }
  if (project === list.dataset.orderProject) {
    const own = dragged.dataset.orderItem ?? "";
    const inside =
      dragged.dataset.moveKind === "subproject" && (path === own || path.startsWith(`${own}/`));
    if (parent === list.dataset.orderParent || inside) {
      return null;
    }
  }
  return { project, parent, path };
}

async function moveEntry(entry: HTMLElement, target: MoveTarget): Promise<void> {
  const project = entry.parentElement?.dataset.orderProject ?? "";
  const { moveKind: kind, moveId: id = "", moveHash: hash, orderItem: path = "" } = entry.dataset;
  const isDocument = kind === "document";
  const collection = isDocument ? "documents" : "subprojects";
  const body = isDocument
    ? {
        target_project_id: target.project,
        subproject_id: target.parent,
        filename: path.slice(path.lastIndexOf("/") + 1),
        expected_hash: hash,
      }
    : { target_project_id: target.project, target_parent_id: target.parent };
  let failure: string;
  try {
    const response = await signedFetch(
      `/api/projects/${encodeURIComponent(project)}/${collection}/${encodeURIComponent(id)}/move`,
      {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      }
    );
    if (response.ok) {
      const moved = (await response.json()) as { id: string };
      const route = isDocument ? "doc" : "subprojects";
      const shown = `/projects/${project}/${route}/${id}`;
      const next = `/projects/${target.project}/${route}/${moved.id}`;
      if (window.location.pathname === shown && next !== shown) {
        window.location.assign(next);
      }
      return;
    }
    failure = readError(response.status, await response.text()).message;
  } catch {
    failure = "Could not reach the server.";
  }
  showToast(failure);
}

function initOrderDragging(): void {
  let dragged: HTMLElement | null = null;
  let dropTarget: HTMLElement | null = null;
  let moveInto: MoveTarget | null = null;

  const clearDropTarget = (): void => {
    dropTarget?.classList.remove("is-drop-before", "is-drop-after", "is-drop-into");
    dropTarget = null;
    moveInto = null;
  };

  const findSibling = (target: EventTarget | null): HTMLElement | null => {
    let item = target instanceof Element ? target.closest<HTMLElement>("[data-order-item]") : null;
    while (item && item.parentElement !== dragged?.parentElement) {
      item = item.parentElement?.closest<HTMLElement>("[data-order-item]") ?? null;
    }
    return item;
  };

  document.addEventListener("dragstart", (event: DragEvent) => {
    const target = event.target instanceof Element ? event.target : null;
    if (!target?.matches("[data-order-item], [data-order-handle]") || !event.dataTransfer) {
      return;
    }
    dragged = target.closest<HTMLElement>("[data-order-item]");
    if (!dragged) {
      return;
    }
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("text/plain", dragged.dataset.orderItem ?? "");
    if (target !== dragged) {
      event.dataTransfer.setDragImage(dragged, 12, 12);
    }
    dragged.classList.add("is-dragging");
  });

  const trackDrop = (event: DragEvent): void => {
    if (!dragged) {
      return;
    }
    clearDropTarget();
    const item = findSibling(event.target);
    const folder =
      event.target instanceof Element
        ? event.target.closest<HTMLElement>("[data-drop-project]")
        : null;
    const target = folder ? moveTarget(dragged, folder) : null;
    if (folder && target) {
      const rect = folder.getBoundingClientRect();
      const at = (event.clientY - rect.top) / rect.height;
      // The edges of a sibling folder still reorder.
      const reorders = item !== null && folder.closest("[data-order-item]") === item && (at < 0.25 || at > 0.75);
      if (!reorders) {
        event.preventDefault();
        dropTarget = folder;
        moveInto = target;
        folder.classList.add("is-drop-into");
        return;
      }
    }
    if (!item) {
      return;
    }
    event.preventDefault();
    if (item === dragged) {
      return;
    }
    const rect = item.getBoundingClientRect();
    const before = event.clientY < rect.top + rect.height / 2;
    dropTarget = item;
    item.classList.add(before ? "is-drop-before" : "is-drop-after");
  };
  // Without dragenter, releasing right after entering an item would cancel the drop.
  document.addEventListener("dragenter", trackDrop);
  document.addEventListener("dragover", trackDrop);

  document.addEventListener("drop", (event: DragEvent) => {
    if (!dragged) {
      return;
    }
    event.preventDefault();
    if (moveInto) {
      void moveEntry(dragged, moveInto);
      return;
    }
    const list = dragged.parentElement;
    if (!dropTarget || !list) {
      return;
    }
    const previous = orderPaths(list);
    if (dropTarget.classList.contains("is-drop-before")) {
      dropTarget.before(dragged);
    } else {
      dropTarget.after(dragged);
    }
    if (orderPaths(list).join("\n") !== previous.join("\n")) {
      commitOrder(list, previous);
    }
  });

  document.addEventListener("dragend", () => {
    dragged?.classList.remove("is-dragging");
    dragged = null;
    clearDropTarget();
  });
}

function initInlineRename(root: ParentNode): void {
  root.querySelectorAll<HTMLFormElement>("[data-inline-rename-form]").forEach((form) => {
    const container = form.parentElement;
    const display = container?.querySelector<HTMLElement>("[data-inline-rename-display]");
    const startBtn = display?.querySelector<HTMLButtonElement>("[data-inline-rename-start]");
    const cancelBtn = form.querySelector<HTMLButtonElement>("[data-inline-rename-cancel]");
    const input = form.querySelector<HTMLInputElement>("[data-inline-rename-input]");

    if (!display || !startBtn || !input || form.dataset.bound === "true") {
      return;
    }
    form.dataset.bound = "true";

    const originalInputValue = input.value;
    const errorBox = form.querySelector<HTMLElement>("[data-form-error]");

    const clearError = (): void => {
      if (errorBox) {
        errorBox.textContent = "";
        errorBox.setAttribute("hidden", "");
      }
    };

    const openEditor = (): void => {
      display.setAttribute("hidden", "");
      form.removeAttribute("hidden");
      input.value = originalInputValue;
      clearError();
      input.focus();
      input.select();
    };

    const closeEditor = (): void => {
      form.setAttribute("hidden", "");
      display.removeAttribute("hidden");
      input.value = originalInputValue;
      clearError();
    };

    startBtn.addEventListener("click", openEditor);
    cancelBtn?.addEventListener("click", closeEditor);

    input.addEventListener("keydown", (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        closeEditor();
      }
    });

    form.addEventListener("htmx:configRequest", (event: Event) => {
      const detail = (event as CustomEvent<{ parameters: Record<string, string> }>).detail;

      const nextName = input.value.trim();
      const originalName = form.dataset.originalName ?? originalInputValue;
      if (!nextName || nextName === originalName) {
        event.preventDefault();
        closeEditor();
        return;
      }
      if (detail?.parameters) {
        detail.parameters["name"] = nextName;
      }
    });
  });
}

document.addEventListener("DOMContentLoaded", () => {
  initSidebarToggle();
  initTocToggle();
  initPageWidth();
  initFileJump(document);
  initTreeToggles();
  initMenuControls();
  initModalControls();
  initClickableRows();
  initOrderDragging();
  initInlineRename(document);
  initHtmxErrorFeedback();
  initConfirmDialog();
  initLoginDialog();
  initAccountMenu(showToast);
  updateRelativeTimestamps(document);
  initSearch();
  initOllamaBanner();
  initFloatingCrumbs();
  initJumps();
  initFlash(initDiagrams());
  initLive(initReplaced);
});

document.body?.addEventListener("htmx:afterSwap", (event: Event) => {
  const target = (event as CustomEvent<{ target?: ParentNode }>).detail?.target ?? document;
  initInlineRename(target);
  updateRelativeTimestamps(target);
});
