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
  window.htmx.trigger(textarea, "refresh-preview");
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

function initEditorShortcuts(): void {
  document.addEventListener("keydown", (event: KeyboardEvent) => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
      const form = document.querySelector<HTMLFormElement>("form[data-editor-form]");
      if (form) {
        event.preventDefault();
        window.htmx.trigger(form, "submit");
      }
    }
  });
}

function formValues(form: HTMLFormElement): string {
  return JSON.stringify([...new FormData(form)]);
}

// Repairs and Rescan reload the page, which would drop unsaved text without asking.
function initUnsavedTextGuard(): void {
  const form = document.querySelector<HTMLFormElement>("form[data-editor-form]");
  if (!form) {
    return;
  }

  let saved = formValues(form);
  let submitted = saved;

  // The preview requests of the textarea bubble through the form too.
  form.addEventListener("htmx:beforeRequest", (event: Event) => {
    if (event.target === form) {
      submitted = formValues(form);
    }
  });
  // Sent before htmx follows `HX-Redirect`.
  form.addEventListener("htmx:beforeOnLoad", (event: Event) => {
    const status = (event as CustomEvent<{ xhr?: XMLHttpRequest }>).detail?.xhr?.status ?? 0;
    if (event.target === form && status >= 200 && status < 300) {
      saved = submitted;
    }
  });
  window.addEventListener("beforeunload", (event: BeforeUnloadEvent) => {
    if (formValues(form) !== saved) {
      event.preventDefault();
      event.returnValue = "";
    }
  });
}

document.addEventListener("DOMContentLoaded", () => {
  initUnsavedTextGuard();
  initEditorShortcuts();
  initEditorContainers(document);
});

document.body?.addEventListener("htmx:afterSwap", (event: Event) => {
  const target = (event as CustomEvent<{ target?: ParentNode }>).detail?.target ?? document;
  initEditorContainers(target);
});
