import htmx from "htmx.org";

declare global {
  interface Window {
    htmx: typeof htmx;
  }
}

window.htmx = htmx;

type EditorMode = "code" | "split" | "preview";

const EDITOR_MODE_KEY = "ai_knowledge_editor_mode";

function isEditorMode(value: string | null): value is EditorMode {
  return value === "code" || value === "split" || value === "preview";
}

function getSavedEditorMode(): EditorMode {
  try {
    const saved = window.localStorage.getItem(EDITOR_MODE_KEY);
    if (isEditorMode(saved)) {
      return saved;
    }
  } catch {
    // Ignore storage access errors (e.g., restricted browser contexts)
  }
  return "split";
}

function saveEditorMode(mode: EditorMode): void {
  try {
    window.localStorage.setItem(EDITOR_MODE_KEY, mode);
  } catch {
    // Ignore storage access errors
  }
}

function triggerPreviewRefresh(textarea: HTMLTextAreaElement): void {
  htmx.trigger(textarea, "refresh-preview");
}

function applyEditorMode(container: HTMLElement, mode: EditorMode, refresh: boolean): void {
  const prevMode = container.dataset.editorMode;
  container.dataset.editorMode = mode;

  const buttons = container.querySelectorAll<HTMLButtonElement>("[data-set-editor-mode]");
  buttons.forEach((btn) => {
    const active = btn.dataset.setEditorMode === mode;
    btn.classList.toggle("is-active", active);
    btn.setAttribute("aria-pressed", active ? "true" : "false");
  });

  const textarea = container.querySelector<HTMLTextAreaElement>("[data-editor-input]");
  if (!textarea) {
    return;
  }

  // Only refresh when switching into a mode with a visible preview pane.
  if (refresh && mode !== "code" && prevMode !== mode) {
    triggerPreviewRefresh(textarea);
  }
}

function initEditorContainers(root: ParentNode): void {
  const containers = root.querySelectorAll<HTMLElement>("[data-editor-workspace]");
  containers.forEach((container) => {
    if (container.dataset.editorInitialized === "true") {
      return;
    }
    container.dataset.editorInitialized = "true";

    const initialMode = getSavedEditorMode();
    applyEditorMode(container, initialMode, false);

    const textarea = container.querySelector<HTMLTextAreaElement>("[data-editor-input]");
    if (textarea && initialMode !== "code") {
      triggerPreviewRefresh(textarea);
    }

    container.querySelectorAll<HTMLButtonElement>("[data-set-editor-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const next = btn.dataset.setEditorMode ?? null;
        if (!isEditorMode(next)) {
          return;
        }
        saveEditorMode(next);
        applyEditorMode(container, next, true);
      });
    });

    if (textarea) {
      // Allow Tab indentation inside the Markdown editor textarea
      textarea.addEventListener("keydown", (event: KeyboardEvent) => {
        if (event.key === "Tab") {
          event.preventDefault();
          const start = textarea.selectionStart;
          const end = textarea.selectionEnd;
          const value = textarea.value;
          textarea.value = `${value.slice(0, start)}  ${value.slice(end)}`;
          textarea.selectionStart = start + 2;
          textarea.selectionEnd = start + 2;
          textarea.dispatchEvent(new Event("input", { bubbles: true }));
        }
      });

      // Pause HTMX preview requests when in Code Only mode
      textarea.addEventListener("htmx:beforeRequest", (event: Event) => {
        if (container.dataset.editorMode === "code") {
          event.preventDefault();
        }
      });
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
          const isHidden = el.hasAttribute("hidden");
          if (isHidden) {
            el.removeAttribute("hidden");
            const firstInput = el.querySelector<HTMLElement>("input:not([type='hidden']), textarea, select");
            firstInput?.focus();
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

function initFilenameHelper(root: ParentNode): void {
  const forms = root.querySelectorAll<HTMLFormElement>("[data-doc-create-form]");
  forms.forEach((form) => {
    if (form.dataset.bound === "true") {
      return;
    }
    form.dataset.bound = "true";

    const subprojectSelect = form.querySelector<HTMLSelectElement>("[name='subproject_id']");
    const filenameInput = form.querySelector<HTMLInputElement>("[name='filename']");
    const relPathInput = form.querySelector<HTMLInputElement>("[name='rel_path']");
    if (!filenameInput || !relPathInput) {
      return;
    }

    const syncRelPath = (): void => {
      const sub = (subprojectSelect?.value ?? "").trim().replace(/^\/+|\/+$/g, "");
      let file = filenameInput.value.trim().replace(/^\/+/, "");
      if (file && !file.toLowerCase().endsWith(".md")) {
        file = `${file}.md`;
      }
      relPathInput.value = sub && file ? `${sub}/${file}` : file;
    };

    subprojectSelect?.addEventListener("change", syncRelPath);
    filenameInput.addEventListener("input", syncRelPath);
    form.addEventListener("htmx:configRequest", (event: Event) => {
      syncRelPath();
      const detail = (event as CustomEvent<{ parameters: Record<string, string> }>).detail;
      if (detail && detail.parameters) {
        detail.parameters["rel_path"] = relPathInput.value;
      }
    });
    syncRelPath();
  });
}

function initShortcuts(): void {
  document.addEventListener("keydown", (event: KeyboardEvent) => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
      const form = document.querySelector<HTMLFormElement>("form[data-editor-form]");
      if (form) {
        event.preventDefault();
        htmx.trigger(form, "submit");
      }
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
  initToggleControls();
  initShortcuts();
  initHtmxErrorFeedback();
  initEditorContainers(document);
  initFilenameHelper(document);
});

document.body?.addEventListener("htmx:afterSwap", (event: Event) => {
  const target = (event as CustomEvent<{ target?: ParentNode }>).detail?.target ?? document;
  initEditorContainers(target);
  initFilenameHelper(target);
});
