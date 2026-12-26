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

document.addEventListener("DOMContentLoaded", () => {
  initFilenameHelper(document);
});

document.body?.addEventListener("htmx:afterSwap", (event: Event) => {
  const target = (event as CustomEvent<{ target?: ParentNode }>).detail?.target ?? document;
  initFilenameHelper(target);
});
