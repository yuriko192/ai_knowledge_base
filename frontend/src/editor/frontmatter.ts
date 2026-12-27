// Keeps the frontmatter block out of sight. It stays in the text, so positions match the server's.

import { EditorSelection, EditorState, StateField, Transaction, type Extension, type Text } from "@codemirror/state";
import { Decoration, EditorView } from "@codemirror/view";

/** Where the visible text starts: after the closing fence and one blank line. 0 without frontmatter. */
function bodyStart(doc: Text): number {
  if (doc.lines < 3 || doc.line(1).text !== "---") {
    return 0;
  }
  for (let number = 2; number < doc.lines; number += 1) {
    if (doc.line(number).text === "---") {
      const next = doc.line(number + 1);
      return next.text === "" && number + 1 < doc.lines ? next.to + 1 : next.from;
    }
  }
  return 0;
}

// Computed again only for changes from the server, so that text does not vanish while it is typed.
const hidden = StateField.define<number>({
  create: (state) => bodyStart(state.doc),
  update: (end, transaction) =>
    transaction.docChanged && transaction.annotation(Transaction.remote) ? bodyStart(transaction.newDoc) : end,
  provide: (field) =>
    EditorView.decorations.from(field, (end) =>
      end > 0 ? Decoration.set(Decoration.replace({ block: true }).range(0, end - 1)) : Decoration.none,
    ),
});

/** Moves the cursor and local edits out of the hidden block. */
const guard = EditorState.transactionFilter.of((transaction) => {
  const end = transaction.startState.field(hidden);
  // Undo and redo only replay edits that were already moved out.
  if (end === 0 || transaction.annotation(Transaction.remote) || transaction.isUserEvent("undo") || transaction.isUserEvent("redo")) {
    return transaction;
  }
  let outside = true;
  transaction.changes.iterChangedRanges((from) => {
    outside &&= from >= end;
  });
  const clamp = (selection: EditorSelection): EditorSelection =>
    EditorSelection.create(
      selection.ranges.map((range) => EditorSelection.range(Math.max(range.anchor, end), Math.max(range.head, end))),
      selection.mainIndex,
    );
  if (outside) {
    const selection = transaction.newSelection;
    return selection.ranges.every((range) => range.from >= end)
      ? transaction
      : [transaction, { selection: clamp(selection), sequential: true }];
  }
  const changes: { from: number; to: number; insert: Text }[] = [];
  transaction.changes.iterChanges((from, to, _fromB, _toB, insert) => {
    changes.push({ from: Math.max(from, end), to: Math.max(to, end), insert });
  });
  const set = transaction.startState.changes(changes);
  return {
    changes: set,
    selection: clamp(transaction.startState.selection.map(set, 1)),
    effects: transaction.effects,
    scrollIntoView: transaction.scrollIntoView,
    userEvent: transaction.annotation(Transaction.userEvent),
  };
});

export const hideFrontmatter: Extension = [hidden, guard];

/** The cursor position for a newly opened text. */
export const firstVisible = (state: EditorState): number => state.field(hidden);
