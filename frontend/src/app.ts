import htmx from "htmx.org";

window.htmx = htmx;

const SIDEBAR_COLLAPSED_KEY = "ai_knowledge_sidebar_collapsed";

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
    const detail = (event as CustomEvent<{ xhr?: XMLHttpRequest; target?: HTMLElement }>).detail;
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

    const formFeedback = document.querySelector<HTMLElement>("[data-form-error]");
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

document.addEventListener("DOMContentLoaded", () => {
  initSidebarToggle();
  initMenuControls();
  initToggleControls();
  initHtmxErrorFeedback();
});
