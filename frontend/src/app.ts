import htmx from "htmx.org";

window.htmx = htmx;

const SIDEBAR_COLLAPSED_KEY = "ai_knowledge_sidebar_collapsed";
const SIDEBAR_TREE_COLLAPSED_KEY = "ai_knowledge_sidebar_tree_collapsed";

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

function expandAncestorTreePanels(el: HTMLElement): void {
  let parentPanel = el.closest<HTMLElement>("[data-tree-panel]");
  if (!parentPanel) {
    return;
  }
  const collapsedKeys = getCollapsedTreeKeys();
  let changed = false;
  while (parentPanel) {
    const key = parentPanel.dataset.treePanel;
    if (key && (parentPanel.classList.contains("is-collapsed") || collapsedKeys.has(key))) {
      applyTreeNodeState(key, false);
      collapsedKeys.delete(key);
      changed = true;
    }
    parentPanel = parentPanel.parentElement?.closest<HTMLElement>("[data-tree-panel]") ?? null;
  }
  if (changed) {
    saveCollapsedTreeKeys(collapsedKeys);
  }
}

function initTreeToggles(): void {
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

function initToggleControls(): void {
  document.addEventListener("click", (event: MouseEvent) => {
    const target = event.target as HTMLElement | null;
    if (!target) {
      return;
    }

    const toggleTrigger = target.closest<HTMLElement>("[data-toggle-target]");
    if (toggleTrigger) {
      const targetId = toggleTrigger.dataset.toggleTarget;
      if (targetId) {
        const el = document.getElementById(targetId);
        if (el) {
          const isInCollapsedSidebar =
            document.documentElement.classList.contains("sidebar-collapsed") &&
            Boolean(el.closest("#workspace-sidebar"));
          const isHidden = el.hasAttribute("hidden");
          if (isHidden || isInCollapsedSidebar) {
            if (isInCollapsedSidebar) {
              setSidebarCollapsed(false);
            }
            expandAncestorTreePanels(el);
            el.removeAttribute("hidden");
            const firstInput = el.querySelector<HTMLElement>("input:not([type='hidden']), textarea, select");
            if (isInCollapsedSidebar) {
              window.setTimeout(() => firstInput?.focus(), 80);
            } else {
              firstInput?.focus();
            }
          } else {
            el.setAttribute("hidden", "");
          }
        }
      }
      return;
    }

    const closeTrigger = target.closest<HTMLElement>("[data-close-target]");
    if (closeTrigger) {
      const targetId = closeTrigger.dataset.closeTarget;
      if (targetId) {
        const el = document.getElementById(targetId);
        el?.setAttribute("hidden", "");
      }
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

function initHtmxErrorFeedback(): void {
  document.body.addEventListener("htmx:responseError", (event: Event) => {
    const detail = (event as CustomEvent<{ elt?: HTMLElement; xhr?: XMLHttpRequest; target?: HTMLElement }>).detail;
    const xhr = detail?.xhr;
    if (!xhr) {
      return;
    }

    let message = `Request failed (${xhr.status})`;
    try {
      const parsed = JSON.parse(xhr.responseText) as { error?: { message?: string }; message?: string };
      message = parsed.error?.message ?? parsed.message ?? message;
    } catch {
      if (xhr.responseText && xhr.responseText.length < 300) {
        message = xhr.responseText;
      }
    }

    const formFeedback =
      detail?.elt?.closest("form")?.querySelector<HTMLElement>("[data-form-error]") ??
      document.querySelector<HTMLElement>("[data-form-error]");
    if (formFeedback) {
      formFeedback.textContent = message;
      formFeedback.removeAttribute("hidden");
    } else {
      window.alert(message);
    }
  });

  document.body.addEventListener("htmx:beforeRequest", (event: Event) => {
    const detail = (event as CustomEvent<{ elt?: HTMLElement }>).detail;
    const form = detail?.elt?.closest("form");
    const feedback = form?.querySelector<HTMLElement>("[data-form-error]");
    if (feedback) {
      feedback.textContent = "";
      feedback.setAttribute("hidden", "");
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
    const diffSeconds = Math.max(0, (nowMs - date.getTime()) / 1000);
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

function orderPaths(list: HTMLElement): string[] {
  return [...list.querySelectorAll<HTMLElement>(":scope > [data-order-item]")].map(
    (item) => item.dataset.orderItem ?? ""
  );
}

async function saveOrder(project: string, parent: string, paths: string[]): Promise<void> {
  try {
    const response = await fetch(`/api/projects/${encodeURIComponent(project)}/order`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ parent, paths }),
      keepalive: true,
    });
    if (!response.ok) {
      throw new Error(`Request failed (${response.status})`);
    }
  } catch (error) {
    window.alert(`Could not save the new order. ${error instanceof Error ? error.message : ""}`);
    window.location.reload();
  }
}

function commitOrder(source: HTMLElement): void {
  const project = source.dataset.orderProject ?? "";
  const parent = source.dataset.orderParent ?? "";
  const paths = orderPaths(source);

  // The same folder can be shown in both the sidebar and the project page.
  document.querySelectorAll<HTMLElement>("[data-order-list]").forEach((list) => {
    if (list === source || list.dataset.orderProject !== project || list.dataset.orderParent !== parent) {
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

  // Saves run one at a time so that a slow earlier request cannot overwrite a later order.
  pendingOrderSave = pendingOrderSave.then(() => saveOrder(project, parent, paths));
}

function initOrderDragging(): void {
  let dragged: HTMLElement | null = null;
  let dropTarget: HTMLElement | null = null;

  const clearDropTarget = (): void => {
    dropTarget?.classList.remove("is-drop-before", "is-drop-after");
    dropTarget = null;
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
    const item = findSibling(event.target);
    clearDropTarget();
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
    const list = dragged.parentElement;
    if (!dropTarget || !list) {
      return;
    }
    const previous = orderPaths(list).join("\n");
    if (dropTarget.classList.contains("is-drop-before")) {
      dropTarget.before(dragged);
    } else {
      dropTarget.after(dragged);
    }
    if (orderPaths(list).join("\n") !== previous) {
      commitOrder(list);
    }
  });

  document.addEventListener("dragend", () => {
    dragged?.classList.remove("is-dragging");
    dragged = null;
    clearDropTarget();
  });
}

function buildNewRelPath(raw: string, dirPrefix: string): string {
  let value = raw.trim().replace(/^\/+/, "");
  if (!value) {
    return "";
  }
  if (!value.toLowerCase().endsWith(".md")) {
    value = `${value}.md`;
  }
  if (!value.includes("/") && dirPrefix) {
    return `${dirPrefix}${value}`;
  }
  return value;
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

    const mode = form.dataset.inlineRenameMode ?? "name";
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

      if (mode === "file") {
        const relPathInput = form.querySelector<HTMLInputElement>("[data-inline-rename-rel-path]");
        const dirPrefix = form.dataset.dirPrefix ?? "";
        const originalRelPath = form.dataset.originalRelPath ?? "";
        const nextRelPath = buildNewRelPath(input.value, dirPrefix);
        if (relPathInput) {
          relPathInput.value = nextRelPath;
        }
        if (!nextRelPath || nextRelPath === originalRelPath) {
          event.preventDefault();
          closeEditor();
          return;
        }
        if (detail?.parameters) {
          detail.parameters["new_rel_path"] = nextRelPath;
        }
        return;
      }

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
  initTreeToggles();
  initMenuControls();
  initModalControls();
  initToggleControls();
  initClickableRows();
  initOrderDragging();
  initInlineRename(document);
  initHtmxErrorFeedback();
  updateRelativeTimestamps(document);
});

document.body?.addEventListener("htmx:afterSwap", (event: Event) => {
  const target = (event as CustomEvent<{ target?: ParentNode }>).detail?.target ?? document;
  initInlineRename(target);
  updateRelativeTimestamps(target);
});
