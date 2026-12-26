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
  const form = root.querySelector<HTMLFormElement>("[data-inline-rename-form]");
  const display = root.querySelector<HTMLElement>("[data-inline-rename-display]");
  const startBtn = root.querySelector<HTMLButtonElement>("[data-inline-rename-start]");
  const cancelBtn = root.querySelector<HTMLButtonElement>("[data-inline-rename-cancel]");
  const input = root.querySelector<HTMLInputElement>("[data-inline-rename-input]");
  const relPathInput = root.querySelector<HTMLInputElement>("[data-inline-rename-rel-path]");

  if (!form || !display || !startBtn || !input || !relPathInput || form.dataset.bound === "true") {
    return;
  }
  form.dataset.bound = "true";

  const dirPrefix = form.dataset.dirPrefix ?? "";
  const originalInputValue = input.value;
  const originalRelPath = form.dataset.originalRelPath ?? "";
  const errorBox = form.querySelector<HTMLElement>("[data-form-error]");

  const openEditor = (): void => {
    display.setAttribute("hidden", "");
    form.removeAttribute("hidden");
    input.value = originalInputValue;
    if (errorBox) {
      errorBox.textContent = "";
      errorBox.setAttribute("hidden", "");
    }
    input.focus();
    input.select();
  };

  const closeEditor = (): void => {
    form.setAttribute("hidden", "");
    display.removeAttribute("hidden");
    input.value = originalInputValue;
    if (errorBox) {
      errorBox.textContent = "";
      errorBox.setAttribute("hidden", "");
    }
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
    const nextRelPath = buildNewRelPath(input.value, dirPrefix);
    relPathInput.value = nextRelPath;
    if (!nextRelPath || nextRelPath === originalRelPath) {
      event.preventDefault();
      closeEditor();
      return;
    }
    const detail = (event as CustomEvent<{ parameters: Record<string, string> }>).detail;
    if (detail?.parameters) {
      detail.parameters["new_rel_path"] = nextRelPath;
    }
  });
}

document.addEventListener("DOMContentLoaded", () => {
  initInlineRename(document);
});

document.body?.addEventListener("htmx:afterSwap", (event: Event) => {
  const target = (event as CustomEvent<{ target?: ParentNode }>).detail?.target ?? document;
  initInlineRename(target);
});
