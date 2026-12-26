interface SubprojectNode {
  id: string;
  parent_id: string | null;
  name: string;
  relative_path: string;
}

const SAME_PROJECT_NOTE = "Preserves document ID when moving within this project.";
const CROSS_PROJECT_NOTE =
  "Cross-project move: creates a new copy in the target project and deletes the original (assigns a new document ID).";

const SVG_NS = "http://www.w3.org/2000/svg";

function createFolderIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("width", "16");
  svg.setAttribute("height", "16");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "1.8");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("folder-picker-icon");

  const path = document.createElementNS(SVG_NS, "path");
  path.setAttribute(
    "d",
    "M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"
  );
  svg.appendChild(path);
  return svg;
}

function createUpIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("width", "15");
  svg.setAttribute("height", "15");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("folder-picker-icon");

  const p1 = document.createElementNS(SVG_NS, "polyline");
  p1.setAttribute("points", "9 14 4 9 9 4");
  const p2 = document.createElementNS(SVG_NS, "path");
  p2.setAttribute("d", "M20 20v-7a4 4 0 0 0-4-4H4");
  svg.appendChild(p1);
  svg.appendChild(p2);
  return svg;
}

function createChevronIcon(): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("width", "14");
  svg.setAttribute("height", "14");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("folder-picker-chevron");

  const poly = document.createElementNS(SVG_NS, "polyline");
  poly.setAttribute("points", "9 18 15 12 9 6");
  svg.appendChild(poly);
  return svg;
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

function parseSubprojects(raw: string | undefined): SubprojectNode[] {
  if (!raw) {
    return [];
  }
  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) {
      return [];
    }
    return parsed.filter(
      (item): item is SubprojectNode =>
        typeof item === "object" &&
        item !== null &&
        typeof (item as SubprojectNode).id === "string" &&
        typeof (item as SubprojectNode).name === "string" &&
        typeof (item as SubprojectNode).relative_path === "string" &&
        ((item as SubprojectNode).parent_id === null ||
          typeof (item as SubprojectNode).parent_id === "string")
    );
  } catch {
    return [];
  }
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

function initMoveModal(root: ParentNode): void {
  const modal = root.querySelector<HTMLElement>("[data-move-modal]");
  const form = modal?.querySelector<HTMLFormElement>("[data-doc-move-form]");
  if (!modal || !form || modal.dataset.bound === "true") {
    return;
  }
  modal.dataset.bound = "true";

  const projectSelect = form.querySelector<HTMLSelectElement>("[name='target_project_id']");
  const subprojectInput = form.querySelector<HTMLInputElement>("[data-move-subproject-input]");
  const breadcrumbsEl = form.querySelector<HTMLElement>("[data-folder-breadcrumbs]");
  const listEl = form.querySelector<HTMLElement>("[data-folder-list]");
  const previewEl = form.querySelector<HTMLElement>("[data-move-preview]");
  const noteEl = form.querySelector<HTMLElement>("[data-move-note]");
  const submitBtn = form.querySelector<HTMLButtonElement>("[data-move-submit]");
  const errorBox = form.querySelector<HTMLElement>("[data-form-error]");

  if (!projectSelect || !subprojectInput || !breadcrumbsEl || !listEl) {
    return;
  }

  const currentProjectId = form.dataset.currentProjectId ?? "";
  const currentSubproject = form.dataset.currentSubproject ?? "";
  const currentFilename = form.dataset.currentFilename ?? "";

  let activeDir = currentSubproject;
  let subprojects: SubprojectNode[] = [];

  const getSelectedOption = (): HTMLOptionElement | undefined => projectSelect.selectedOptions[0];

  const getChildrenOf = (parentId: string | null): SubprojectNode[] =>
    subprojects.filter((s) => (s.parent_id ?? "") === (parentId ?? ""));

  const findById = (id: string): SubprojectNode | undefined =>
    subprojects.find((s) => s.id === id);

  const getAncestors = (dirId: string): SubprojectNode[] => {
    const chain: SubprojectNode[] = [];
    let cursor: string | null = dirId || null;
    while (cursor) {
      const node = findById(cursor);
      if (!node) {
        break;
      }
      chain.unshift(node);
      cursor = node.parent_id;
    }
    return chain;
  };

  const renderState = (): void => {
    const opt = getSelectedOption();
    const slug = opt?.dataset.slug ?? "";
    const projectName = opt?.dataset.name ?? slug;

    subprojectInput.value = activeDir;

    // 1. Render clickable breadcrumbs
    breadcrumbsEl.innerHTML = "";
    const ancestors = getAncestors(activeDir);

    const rootBtn = document.createElement("button");
    rootBtn.type = "button";
    rootBtn.className =
      ancestors.length === 0 ? "folder-crumb is-current" : "folder-crumb";
    rootBtn.textContent = projectName ? `${projectName} (root)` : "(root)";
    rootBtn.addEventListener("click", () => {
      if (activeDir !== "") {
        activeDir = "";
        renderState();
      }
    });
    breadcrumbsEl.appendChild(rootBtn);

    ancestors.forEach((node, idx) => {
      const sep = document.createElement("span");
      sep.className = "folder-crumb-sep";
      sep.textContent = "/";
      breadcrumbsEl.appendChild(sep);

      const crumbBtn = document.createElement("button");
      crumbBtn.type = "button";
      const isLast = idx === ancestors.length - 1;
      crumbBtn.className = isLast ? "folder-crumb is-current" : "folder-crumb";
      crumbBtn.textContent = node.name;
      crumbBtn.title = node.relative_path;
      crumbBtn.addEventListener("click", () => {
        if (activeDir !== node.id) {
          activeDir = node.id;
          renderState();
        }
      });
      breadcrumbsEl.appendChild(crumbBtn);
    });

    // 2. Render directory list
    listEl.innerHTML = "";

    if (activeDir !== "") {
      const currentNode = findById(activeDir);
      const parentId = currentNode?.parent_id ?? "";
      const upBtn = document.createElement("button");
      upBtn.type = "button";
      upBtn.className = "folder-picker-item is-parent";
      upBtn.appendChild(createUpIcon());

      const label = document.createElement("span");
      label.className = "folder-picker-item-name";
      label.textContent = "..";
      upBtn.appendChild(label);

      const hint = document.createElement("span");
      hint.className = "folder-picker-item-meta";
      hint.textContent = parentId ? findById(parentId)?.name ?? parentId : "Project root";
      upBtn.appendChild(hint);

      upBtn.addEventListener("click", () => {
        activeDir = parentId;
        renderState();
      });
      listEl.appendChild(upBtn);
    }

    const children = getChildrenOf(activeDir || null);
    if (children.length === 0) {
      const empty = document.createElement("div");
      empty.className = "folder-picker-empty";
      empty.textContent =
        activeDir === ""
          ? "No subdirectories in this project. File will move to the project root."
          : "No subdirectories inside this folder.";
      listEl.appendChild(empty);
    } else {
      for (const child of children) {
        const grandChildren = getChildrenOf(child.id);
        const itemBtn = document.createElement("button");
        itemBtn.type = "button";
        itemBtn.className = "folder-picker-item";
        itemBtn.title = child.relative_path;
        itemBtn.dataset.folderId = child.id;

        itemBtn.appendChild(createFolderIcon());

        const nameSpan = document.createElement("span");
        nameSpan.className = "folder-picker-item-name";
        nameSpan.textContent = child.name;
        itemBtn.appendChild(nameSpan);

        const folderSegment = child.relative_path.split("/").pop() ?? child.relative_path;
        if (child.name !== folderSegment) {
          const pathSpan = document.createElement("span");
          pathSpan.className = "folder-picker-item-path mono";
          pathSpan.textContent = folderSegment;
          itemBtn.appendChild(pathSpan);
        }

        if (grandChildren.length > 0) {
          const countSpan = document.createElement("span");
          countSpan.className = "folder-picker-item-meta";
          countSpan.textContent =
            grandChildren.length === 1
              ? "1 folder"
              : `${grandChildren.length} folders`;
          itemBtn.appendChild(countSpan);
          itemBtn.appendChild(createChevronIcon());
        }

        itemBtn.addEventListener("click", () => {
          activeDir = child.id;
          renderState();
        });

        listEl.appendChild(itemBtn);
      }
    }

    // 3. Update destination preview, cross-project note, and submit button state
    const relPath = activeDir ? `${activeDir}/${currentFilename}` : currentFilename;
    if (previewEl) {
      previewEl.textContent = slug ? `${slug}/${relPath}` : relPath;
    }

    const isSameProject = projectSelect.value === currentProjectId;
    if (noteEl) {
      noteEl.textContent = isSameProject ? SAME_PROJECT_NOTE : CROSS_PROJECT_NOTE;
      noteEl.classList.toggle("is-cross-project", !isSameProject);
    }

    if (submitBtn) {
      submitBtn.disabled = isSameProject && activeDir === currentSubproject;
    }
  };

  const loadProjectSubprojects = (preserveCurrentDir: boolean): void => {
    const opt = getSelectedOption();
    subprojects = parseSubprojects(opt?.dataset.subprojects);
    if (
      preserveCurrentDir &&
      projectSelect.value === currentProjectId &&
      (currentSubproject === "" || subprojects.some((s) => s.id === currentSubproject))
    ) {
      activeDir = currentSubproject;
    } else {
      activeDir = "";
    }
    renderState();
  };

  const openModal = (): void => {
    projectSelect.value = currentProjectId;
    if (errorBox) {
      errorBox.textContent = "";
      errorBox.setAttribute("hidden", "");
    }
    loadProjectSubprojects(true);
    modal.removeAttribute("hidden");
    projectSelect.focus();
  };

  const closeModal = (): void => {
    modal.setAttribute("hidden", "");
  };

  document.querySelectorAll<HTMLElement>("[data-open-move-modal]").forEach((btn) => {
    btn.addEventListener("click", openModal);
  });

  modal.querySelectorAll<HTMLElement>("[data-close-move-modal]").forEach((btn) => {
    btn.addEventListener("click", closeModal);
  });

  modal.addEventListener("click", (event: MouseEvent) => {
    if (event.target === modal) {
      closeModal();
    }
  });

  document.addEventListener("keydown", (event: KeyboardEvent) => {
    if (event.key === "Escape" && !modal.hasAttribute("hidden")) {
      event.preventDefault();
      closeModal();
    }
  });

  projectSelect.addEventListener("change", () => {
    if (errorBox) {
      errorBox.textContent = "";
      errorBox.setAttribute("hidden", "");
    }
    loadProjectSubprojects(true);
  });

  form.addEventListener("htmx:configRequest", (event: Event) => {
    const isSameProject = projectSelect.value === currentProjectId;
    if (isSameProject && activeDir === currentSubproject) {
      event.preventDefault();
      closeModal();
    }
  });

  loadProjectSubprojects(true);
}

document.addEventListener("DOMContentLoaded", () => {
  initInlineRename(document);
  initMoveModal(document);
});

document.body?.addEventListener("htmx:afterSwap", (event: Event) => {
  const target = (event as CustomEvent<{ target?: ParentNode }>).detail?.target ?? document;
  initInlineRename(target);
  initMoveModal(target);
});
