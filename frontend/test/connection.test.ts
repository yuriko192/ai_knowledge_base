import assert from "node:assert/strict";
import { beforeEach, mock, test } from "node:test";

import { EditorState, type TransactionSpec } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";

import type { DraftView } from "../src/editor/api";
import { DraftConnection } from "../src/editor/connection";
import { RETRY_MS } from "../src/stream";

// A hidden tab opens no stream, so only the requests with changes are left.
Object.assign(globalThis, { window: globalThis, document: { hidden: true } });

const failure = (status: number, code: string): Response =>
  Response.json({ error: { code, message: code } }, { status });

let replies: Response[];
let requests: number;

beforeEach(() => {
  mock.timers.reset();
  mock.timers.enable({ apis: ["setTimeout"] });
  requests = 0;
  globalThis.fetch = (() => {
    requests += 1;
    return Promise.resolve(replies.shift() ?? Response.json({ version: 1, hash: "new" }));
  }) as typeof fetch;
});

async function settle(): Promise<void> {
  for (let i = 0; i < 20; i += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
}

/** An editor in which the user typed something. */
function typed(): { connection: DraftConnection; seen: string[]; refused: string[] } {
  const seen: string[] = [];
  const refused: string[] = [];
  const draft = { draft_id: "d", document_id: null, hash: "old", session: "s", version: 0, content: "a" };
  const connection = new DraftConnection("/api/projects/p", draft as unknown as DraftView, {
    status: (text) => seen.push(text),
    live: () => {},
    closed: () => {},
    refused: (message) => refused.push(message),
  });
  const view = {
    state: EditorState.create({ doc: "a", extensions: connection.extension() }),
    dispatch(spec: TransactionSpec) {
      this.state = this.state.update(spec).state;
    },
  };
  connection.attach(view as unknown as EditorView);
  view.dispatch({ changes: { from: 1, insert: "b" } });
  return { connection, seen, refused };
}

for (const [status, code] of [
  [401, "LOGIN_REQUIRED"],
  [403, "CLOCK_SKEW"],
] as const) {
  test(`${code} keeps the changes and sends them again`, async () => {
    replies = [failure(status, code)];
    const { connection, seen, refused } = typed();
    void connection.send();
    await settle();
    assert.equal(seen.at(-1), "Not saved. Log in to continue.");
    assert.ok(connection.unsent());

    mock.timers.tick(RETRY_MS[1]);
    await settle();
    mock.timers.tick(1000);
    await settle();
    assert.equal(requests, 2);
    assert.equal(seen.at(-1), "Draft saved");
    assert.ok(!connection.unsent());
    assert.deepEqual(refused, []);
  });
}

test("another refusal is final", async () => {
  replies = [failure(403, "FORBIDDEN")];
  const { connection, seen, refused } = typed();
  await connection.send();
  mock.timers.tick(60_000);
  await settle();
  assert.equal(requests, 1);
  assert.equal(seen.at(-1), "Not saved.");
  assert.equal(refused.length, 1);
});
