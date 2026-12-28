import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { markdown } from "@codemirror/lang-markdown";
import { Compartment, EditorState } from "@codemirror/state";
import { EditorView, keymap, placeholder } from "@codemirror/view";

import { apiFetch } from "../auth/request";
import { errorMessage, json, request, ApiError, type DraftView, type LiveState } from "../editor/api";
import { DraftConnection, type ClosedReason } from "../editor/connection";
import { firstVisible, hideFrontmatter } from "../editor/frontmatter";
import { scrollSync, type ScrollSync } from "../editor/scroll_sync";
import { uploads } from "../editor/uploads";

type EditorMode = "code" | "split" | "preview";

const EDITOR_MODE_KEY = "ai_knowledge_editor_mode";
const SYNC_SCROLL_KEY = "ai_knowledge_editor_sync_scroll";
const PREVIEW_AFTER_MS = 300;

function isEditorMode(value: string | null | undefined): value is EditorMode {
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

function getSavedSyncScroll(): boolean {
  try {
    return window.localStorage.getItem(SYNC_SCROLL_KEY) !== "off";
  } catch {
    return true;
  }
}

function saveSyncScroll(enabled: boolean): void {
  try {
    window.localStorage.setItem(SYNC_SCROLL_KEY, enabled ? "on" : "off");
  } catch {
    // Ignore storage access errors
  }
}

async function initEditor(root: HTMLElement): Promise<void> {
  const part = <T extends HTMLElement = HTMLElement>(name: string): T | null =>
    root.querySelector<T>(`[data-editor-${name}]`);
  const projectId = root.dataset.projectId ?? "";
  const documentId = root.dataset.documentId ?? "";
  const base = `/api/projects/${projectId}`;
  // In the page header, outside the workspace.
  const status = document.querySelector<HTMLElement>("[data-editor-status]")!;
  const notice = part("notice")!;
  const errorBox = root.querySelector<HTMLElement>("[data-form-error]")!;
  const preview = part("preview")!;
  const diffBox = part("diff")!;
  const saveButton = part<HTMLButtonElement>("save")!;
  const discardButton = part<HTMLButtonElement>("discard")!;
  const saveDialog = part<HTMLDialogElement>("save-dialog")!;
  const summaryInput = part<HTMLInputElement>("summary")!;

  const showError = (message: string): void => {
    errorBox.textContent = message;
    errorBox.hidden = !message;
  };

  let live: LiveState | null = null;
  // Set once this page saves or discards, which the stream also reports.
  let leaving = false;
  // What the stream reported meanwhile. Shown if the save or discard fails.
  let closedMeanwhile: (() => void) | null = null;
  let previewTimer: number | undefined;
  let previewsSent = 0;
  let sync: ScrollSync | null = null;
  const editable = new Compartment();
  let loggedOut = false;
  const showStatus = (text: string): void => {
    status.textContent = loggedOut && text && text !== "Draft saved" ? "Not saved. Log in to continue." : text;
  };

  const initial = await request<DraftView>(`${base}/drafts/${root.dataset.draftId}`);

  const connection = new DraftConnection(base, initial, {
    status: showStatus,
    live: (state) => showLiveNote(state),
    closed: (reason, savedId, unsent) => showClosed(reason, savedId, unsent),
    refused: (message) => showError(message),
  });

  const draftUrl = (rest = ""): string => `${base}/drafts/${connection.draftId}${rest}`;

  const refreshPreview = async (): Promise<void> => {
    if (root.dataset.editorMode === "code") {
      return;
    }
    const query = new URLSearchParams({ project_id: projectId, draft_id: connection.draftId });
    const sent = ++previewsSent;
    try {
      const response = await apiFetch(`/api/preview?${query}`, json("POST", { content: view.state.doc.toString() }));
      if (!response.ok) {
        return;
      }
      const next = document.createElement("div");
      next.innerHTML = await response.text();
      // Drawn before they are shown, so that nothing flickers.
      await window.akDrawDiagrams?.(next);
      // An answer to an older request must not replace a newer preview.
      if (sent === previewsSent) {
        const replace = (): void => {
          preview.replaceChildren(...next.childNodes);
        };
        (window.akKeepOpen ?? ((_, run) => run()))(preview, replace);
        sync?.align();
      }
    } catch {
      // The next change tries again.
    }
  };

  const view = new EditorView({
    parent: part("host")!,
    state: EditorState.create({
      doc: initial.content,
      extensions: [
        history(),
        keymap.of([
          {
            key: "Tab",
            run: (target) => {
              target.dispatch(target.state.replaceSelection("  "), { userEvent: "input" });
              return true;
            },
          },
          ...defaultKeymap,
          ...historyKeymap,
        ]),
        markdown(),
        hideFrontmatter,
        EditorView.lineWrapping,
        EditorView.contentAttributes.of({ spellcheck: "false", "aria-label": "Markdown" }),
        placeholder("# Document Title"),
        editable.of([]),
        connection.extension(),
        uploads(() => draftUrl("/attachments"), showError),
        EditorView.updateListener.of((update) => {
          // Heights of lines that were not drawn yet are estimates, so measuring them moves headings.
          if (update.geometryChanged) {
            requestAnimationFrame(() => sync?.align());
          }
          if (!update.docChanged) {
            return;
          }
          // Called again once the view has finished this update.
          queueMicrotask(() => connection.changed());
          window.clearTimeout(previewTimer);
          previewTimer = window.setTimeout(() => void refreshPreview(), PREVIEW_AFTER_MS);
        }),
      ],
    }),
  });

  view.dispatch({ selection: { anchor: firstVisible(view.state) } });
  sync = scrollSync(view, preview);

  const setReadOnly = (readOnly: boolean): void => {
    view.dispatch({
      effects: editable.reconfigure(readOnly ? [EditorState.readOnly.of(true), EditorView.editable.of(false)] : []),
    });
    saveButton.disabled = readOnly;
    discardButton.disabled = readOnly;
  };

  const link = (href: string, text: string): HTMLAnchorElement => {
    const anchor = document.createElement("a");
    anchor.href = href;
    anchor.textContent = text;
    return anchor;
  };

  const actionButton = (text: string, action: () => void): HTMLButtonElement => {
    const element = document.createElement("button");
    element.type = "button";
    element.className = "btn btn-sm";
    element.textContent = text;
    element.addEventListener("click", action);
    return element;
  };

  const showNotice = (...parts: (string | Node)[]): void => {
    notice.replaceChildren(...parts);
    notice.hidden = parts.length === 0;
  };

  async function toggleDiff(): Promise<void> {
    if (!diffBox.hidden) {
      diffBox.hidden = true;
      return;
    }
    type Cell = { number: number; text: string } | null;
    try {
      const { hunks } = await request<{ hunks: { old: Cell; new: Cell; changed: boolean }[][] }>(draftUrl("/diff"));
      const tables = hunks.map((rows) => {
        const table = document.createElement("table");
        table.className = "diff-table";
        for (const row of rows) {
          const line = table.insertRow();
          for (const [cell, changedClass] of [
            [row.old, "diff-removed"],
            [row.new, "diff-added"],
          ] as const) {
            const number = line.insertCell();
            number.className = "diff-number";
            number.textContent = cell ? String(cell.number) : "";
            const text = line.insertCell();
            text.className = !cell ? "diff-none" : row.changed ? changedClass : "diff-same";
            text.textContent = cell?.text ?? "";
          }
        }
        return table;
      });
      diffBox.replaceChildren(...(tables.length > 0 ? tables : ["The text is the same."]));
      diffBox.hidden = false;
    } catch (error) {
      showError(errorMessage(error));
    }
  }

  function showLiveNote(state: LiveState): void {
    live = state.live_hash ? state : null;
    if (!live) {
      showNotice();
      diffBox.hidden = true;
      return;
    }
    const when = live.changed_at ? new Date(live.changed_at).toLocaleString() : "";
    const parts: (string | Node)[] = [
      `The live document was changed outside the app${when ? ` on ${when}` : ""}. Save to Live replaces that version. It stays in the history. `,
      actionButton("Show Changes", () => void toggleDiff()),
    ];
    if (live.commit_hash) {
      parts.push(" ", link(`/projects/${projectId}/commits/${live.commit_hash}`, "Open Commit"));
    }
    showNotice(...parts);
  }

  function showClosed(reason: ClosedReason, savedId: string | null, unsent: boolean): void {
    if (leaving) {
      closedMeanwhile = () => showClosed(reason, savedId, unsent);
      return;
    }
    status.textContent = "";
    if (reason === "deleted") {
      setReadOnly(true);
      showNotice("This document was deleted.");
      return;
    }
    const target = savedId ? `/projects/${projectId}/doc/${savedId}` : `/projects/${projectId}`;
    const text = {
      saved: "This draft was saved elsewhere. ",
      discarded: "This draft was discarded elsewhere. ",
      gone: "This draft no longer exists. It was saved or discarded elsewhere, or its project was deleted. ",
    }[reason];
    const parts: (string | Node)[] = [text, link(target, savedId ? "Open the document" : "Open the project")];
    if (unsent && savedId) {
      parts.push(
        " ",
        actionButton("Start a New Draft", () => {
          connection
            .startNewDraft(savedId)
            .then(() => {
              setReadOnly(false);
              window.history.replaceState(null, "", `/projects/${projectId}/doc/${savedId}/edit`);
            })
            .catch((error: unknown) => showError(errorMessage(error)));
        }),
      );
    } else {
      setReadOnly(true);
    }
    showNotice(...parts);
  }

  const stay = (): void => {
    leaving = false;
    closedMeanwhile?.();
    closedMeanwhile = null;
  };

  const askSummary = (): void => {
    if (saveButton.disabled || saveDialog.open) {
      return;
    }
    // Escape closes without setting a value, so the last one must not remain.
    saveDialog.returnValue = "";
    saveDialog.showModal();
  };

  const saveToLive = async (): Promise<void> => {
    if (saveButton.disabled) {
      return;
    }
    saveButton.disabled = true;
    showError("");
    const location = part<HTMLSelectElement>("location")?.value;
    try {
      if (!(await connection.flush())) {
        showError(connection.refused || "Not all changes are saved to the draft yet. Try again.");
        return;
      }
      leaving = true;
      const saved = await request<{ id: string }>(
        draftUrl("/save"),
        json("POST", {
          expected_hash: connection.hash,
          base_blob_hash: live?.live_hash,
          summary: summaryInput.value,
          subproject_id: location === "__keep__" ? undefined : location,
          filename: part<HTMLInputElement>("filename")?.value,
        }),
      );
      window.location.assign(`/projects/${projectId}/doc/${saved.id}`);
    } catch (error) {
      stay();
      const reason = error instanceof ApiError ? error.failure.reason : undefined;
      showError(reason === "draft_changed" ? "The draft changed while saving. Check it and save again." : errorMessage(error));
    } finally {
      saveButton.disabled = view.state.readOnly;
    }
  };

  saveButton.addEventListener("click", askSummary);
  saveDialog.addEventListener("close", () => {
    if (saveDialog.returnValue === "ok") {
      void saveToLive();
    }
  });
  discardButton.addEventListener("click", () => {
    if (!window.confirm("Discard this draft? It cannot be restored.")) {
      return;
    }
    leaving = true;
    request(draftUrl(), { method: "DELETE" })
      .then(() => {
        window.location.assign(documentId ? `/projects/${projectId}/doc/${documentId}` : `/projects/${projectId}`);
      })
      .catch((error: unknown) => {
        stay();
        showError(errorMessage(error));
      });
  });
  document.addEventListener("keydown", (event: KeyboardEvent) => {
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
      event.preventDefault();
      askSummary();
    }
  });
  // A browser allows few connections, so hidden tabs give theirs up.
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
      void connection.flush();
      connection.disconnect();
    } else {
      connection.connect();
    }
  });
  window.addEventListener("beforeunload", (event: BeforeUnloadEvent) => {
    if (!leaving && connection.unsent()) {
      event.preventDefault();
      event.returnValue = "";
    }
  });

  const setMode = (mode: EditorMode): void => {
    root.dataset.editorMode = mode;
    root.querySelectorAll<HTMLButtonElement>("[data-set-editor-mode]").forEach((button) => {
      const active = button.dataset.setEditorMode === mode;
      button.classList.toggle("is-active", active);
      button.setAttribute("aria-pressed", String(active));
    });
  };
  setMode(getSavedEditorMode());
  root.querySelectorAll<HTMLButtonElement>("[data-set-editor-mode]").forEach((button) => {
    button.addEventListener("click", () => {
      const next = button.dataset.setEditorMode;
      if (isEditorMode(next)) {
        saveEditorMode(next);
        setMode(next);
        sync?.align();
        void refreshPreview();
      }
    });
  });

  const syncButton = part<HTMLButtonElement>("sync-scroll")!;
  const setSyncScroll = (enabled: boolean): void => {
    syncButton.setAttribute("aria-checked", String(enabled));
    sync?.setEnabled(enabled);
  };
  setSyncScroll(getSavedSyncScroll());
  syncButton.addEventListener("click", () => {
    const enabled = syncButton.getAttribute("aria-checked") !== "true";
    saveSyncScroll(enabled);
    setSyncScroll(enabled);
  });

  window.addEventListener("ak:logged-out", () => {
    loggedOut = true;
    if (connection.unsent()) {
      showStatus("Not saved.");
    }
  });
  window.addEventListener("ak:logged-in", () => {
    loggedOut = false;
    void connection.send();
    connection.connect();
    void refreshPreview();
  });
  window.addEventListener("ak:before-logout", (event: Event) => {
    (event as CustomEvent<Promise<unknown>[]>).detail.push(connection.flush());
  });

  connection.attach(view);
  showLiveNote(initial.live);
}

document.addEventListener("DOMContentLoaded", () => {
  const root = document.querySelector<HTMLElement>("[data-editor-workspace]");
  if (root) {
    initEditor(root).catch((error: unknown) => {
      const status = document.querySelector<HTMLElement>("[data-editor-status]");
      if (status) {
        status.textContent = errorMessage(error);
      }
    });
  }
});
