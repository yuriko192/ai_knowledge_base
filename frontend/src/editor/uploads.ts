// Files that are dropped or pasted into the editor.

import { StateEffect, StateField, type Extension } from "@codemirror/state";
import { Decoration, EditorView, WidgetType, type DecorationSet } from "@codemirror/view";

import { errorMessage, request } from "./api";

export interface Uploaded {
  markdown: string;
}

const add = StateEffect.define<{ id: number; pos: number; name: string }>();
const remove = StateEffect.define<number>();

class Placeholder extends WidgetType {
  constructor(private readonly name: string) {
    super();
  }

  override toDOM(): HTMLElement {
    const span = document.createElement("span");
    span.className = "upload-placeholder";
    span.textContent = `Uploading ${this.name}...`;
    return span;
  }
}

// Only a decoration, so that other editors do not see it.
const placeholders = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(set, transaction) {
    let next = set.map(transaction.changes);
    for (const effect of transaction.effects) {
      if (effect.is(add)) {
        const widget = Decoration.widget({ widget: new Placeholder(effect.value.name), id: effect.value.id });
        next = next.update({ add: [widget.range(effect.value.pos)] });
      } else if (effect.is(remove)) {
        next = next.update({ filter: (_from, _to, value) => value.spec.id !== effect.value });
      }
    }
    return next;
  },
  provide: (field) => EditorView.decorations.from(field),
});

function positionOf(view: EditorView, id: number): number | null {
  let found: number | null = null;
  const iterator = view.state.field(placeholders).iter();
  while (iterator.value) {
    if (iterator.value.spec.id === id) {
      found = iterator.from;
    }
    iterator.next();
  }
  return found;
}

let nextId = 0;

export function uploads(url: () => string, failed: (message: string) => void): Extension {
  const upload = async (view: EditorView, file: File, id: number): Promise<void> => {
    const body = new FormData();
    body.append("file", file, file.name || "file");
    try {
      const reply = await request<Uploaded>(url(), { method: "POST", body });
      const pos = positionOf(view, id);
      view.dispatch({
        changes: { from: pos ?? view.state.doc.length, insert: reply.markdown },
        effects: remove.of(id),
      });
    } catch (error) {
      view.dispatch({ effects: remove.of(id) });
      failed(`${file.name}: ${errorMessage(error)}`);
    }
  };

  const files = (view: EditorView, list: readonly File[], pos: number): void => {
    for (const file of list) {
      nextId += 1;
      view.dispatch({ effects: add.of({ id: nextId, pos, name: file.name || "file" }) });
      void upload(view, file, nextId);
    }
  };

  const handlers = EditorView.domEventHandlers({
    paste(event, view) {
      const list = [...(event.clipboardData?.files ?? [])];
      if (list.length === 0 || view.state.readOnly) {
        return false;
      }
      event.preventDefault();
      files(view, list, view.state.selection.main.head);
      return true;
    },
    drop(event, view) {
      const list = [...(event.dataTransfer?.files ?? [])];
      if (list.length === 0 || view.state.readOnly) {
        return false;
      }
      event.preventDefault();
      const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
      files(view, list, pos ?? view.state.selection.main.head);
      return true;
    },
  });

  return [placeholders, handlers];
}
