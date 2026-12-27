// Keeps the editor and the draft on the server the same.

import { collab, getClientID, getSyncedVersion, receiveUpdates, sendableUpdates, type Update } from "@codemirror/collab";
import { ChangeSet, Text, type Extension } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";

import { LineStream, RETRY_MS } from "../stream";
import { ApiError, errorMessage, json, request, type DraftView, type LiveState } from "./api";

const SEND_AFTER_MS = 300;
const SEND_AT_LEAST_MS = 2000;
const SEND_TIMEOUT_MS = 10000;

export type ClosedReason = "saved" | "discarded" | "deleted" | "gone";

export interface ConnectionEvents {
  status(text: string): void;
  live(state: LiveState): void;
  closed(reason: ClosedReason, documentId: string | null, unsent: boolean): void;
  refused(message: string): void;
}

type ServerEvent =
  | { type: "hello"; session: string; version: number; hash: string }
  | { type: "changes"; version: number; hash: string; updates: { client_id: string; changes: unknown }[] }
  | { type: "reset"; session: string; content: string; version: number; hash: string }
  | ({ type: "live_changed" } & LiveState)
  | { type: "closed"; reason: ClosedReason; document_id: string | null };

const toText = (content: string): Text => Text.of(content.split("\n"));

/** The difference between two texts as one change. */
function difference(before: Text, after: Text): ChangeSet {
  const a = before.toString();
  const b = after.toString();
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) {
    start += 1;
  }
  let end = 0;
  while (end < a.length - start && end < b.length - start && a[a.length - 1 - end] === b[b.length - 1 - end]) {
    end += 1;
  }
  return ChangeSet.of({ from: start, to: a.length - end, insert: toText(b.slice(start, b.length - end)) }, a.length);
}

export class DraftConnection {
  draftId: string;
  hash: string;
  private documentId: string | null;
  private session: string;
  // `@codemirror/collab` counts a reset as one change, so this is added to its version.
  private offset: number;
  private confirmed: Text;
  private lastRequest: readonly Update[] | null = null;
  private view: EditorView | null = null;
  private readonly stream: LineStream;
  private sending: Promise<void> | null = null;
  private sendTimer: number | undefined;
  private waitingSince = 0;
  private closed = false;
  // The last request had an old version, so only the stream can bring the missing changes.
  private stale = false;
  // Set when the server will never accept the unsent changes, so they are not sent again.
  refused = "";

  constructor(
    private readonly base: string,
    draft: DraftView,
    private readonly events: ConnectionEvents,
  ) {
    this.draftId = draft.draft_id;
    this.documentId = draft.document_id;
    this.hash = draft.hash;
    this.session = draft.session;
    this.offset = draft.version;
    this.confirmed = toText(draft.content);
    this.stream = new LineStream(
      () => this.url(`/stream?${new URLSearchParams({ version: String(this.version()), session: this.session })}`),
      {
        line: (line) => this.receive(JSON.parse(line) as ServerEvent),
        // A hidden tab has no stream, so it can miss that the draft was closed.
        response: (status) => {
          if (status === 404) {
            this.close("gone", this.documentId);
          }
        },
        lost: () => this.events.status("Not saved. Trying again... The connection was lost."),
      },
    );
  }

  extension(): Extension {
    return collab({ startVersion: 0 });
  }

  attach(view: EditorView): void {
    this.view = view;
    this.events.status("Draft saved");
    this.connect();
  }

  unsent(): boolean {
    return this.view !== null && sendableUpdates(this.view.state).length > 0;
  }

  private url(rest: string): string {
    return `${this.base}/drafts/${this.draftId}${rest}`;
  }

  private version(): number {
    return getSyncedVersion(this.view!.state) + this.offset;
  }

  private confirm(updates: readonly Update[]): void {
    const view = this.view!;
    for (const update of updates) {
      this.confirmed = update.changes.apply(this.confirmed);
    }
    view.dispatch(receiveUpdates(view.state, updates));
    // Its changes fit only the text from before, and whether it was accepted is known now.
    this.lastRequest = null;
  }

  /** Call after every change of the text. */
  changed(): void {
    if (this.closed || !this.unsent()) {
      return;
    }
    if (this.refused) {
      this.events.status("Not saved.");
      return;
    }
    this.events.status("Saving...");
    this.waitingSince ||= Date.now();
    const wait = Math.max(0, Math.min(SEND_AFTER_MS, this.waitingSince + SEND_AT_LEAST_MS - Date.now()));
    this.schedule(wait);
  }

  private schedule(wait: number): void {
    window.clearTimeout(this.sendTimer);
    this.sendTimer = window.setTimeout(() => void this.send(), wait);
  }

  /** Whether sending again is useless. A hidden tab has no stream, so it waits until it is shown. */
  private blocked(): boolean {
    return this.closed || this.refused !== "" || (this.stale && !this.stream.open);
  }

  /** Only one request runs at a time. */
  send(): Promise<void> {
    this.sending ??= this.sendNow().finally(() => {
      this.sending = null;
      if (!this.blocked() && this.unsent()) {
        this.schedule(SEND_AFTER_MS);
      }
    });
    return this.sending;
  }

  private async sendNow(): Promise<void> {
    if (this.closed || this.refused || !this.view || !this.unsent()) {
      return;
    }
    const updates = sendableUpdates(this.view.state);
    const version = this.version();
    const draftId = this.draftId;
    this.lastRequest = updates;
    this.stale = false;
    this.waitingSince = 0;
    try {
      const init = json("POST", {
        version,
        client_id: getClientID(this.view.state),
        session: this.session,
        changes: updates.map((update) => update.changes.toJSON()),
      });
      // A large change gets more time: one second for each million characters.
      init.signal = AbortSignal.timeout(SEND_TIMEOUT_MS + Math.ceil((init.body as string).length / 1000));
      const reply = await request<{ version: number; hash: string }>(this.url("/changes"), init);
      if (draftId !== this.draftId) {
        return;
      }
      // The stream may have confirmed these changes first.
      if (this.version() === version) {
        this.confirm(updates.map((u) => ({ clientID: u.clientID, changes: u.changes })));
        this.hash = reply.hash;
      }
      this.lastRequest = null;
      if (!this.unsent()) {
        this.events.status("Draft saved");
      }
    } catch (error) {
      // A stale version is solved by the changes that the stream brings.
      if (error instanceof ApiError && error.failure.status === 409) {
        this.stale = error.failure.reason === "draft_changed";
        return;
      }
      if (error instanceof ApiError && error.failure.status === 404) {
        if (draftId === this.draftId) {
          this.close("gone", this.documentId);
        }
        return;
      }
      const status = error instanceof ApiError ? error.failure.status : 0;
      // These say that the same request can work later, the first two after a login or with a
      // corrected clock.
      const loggedOut = status === 401 || (error instanceof ApiError && error.failure.code === "CLOCK_SKEW");
      if (status >= 400 && status < 500 && !loggedOut && status !== 408 && status !== 429) {
        const why = status === 413 ? "The change is too large." : errorMessage(error);
        this.refused = `The server refused your changes, so they are not saved. ${why} Copy your text before you leave or reload this page.`;
        this.events.status("Not saved.");
        this.events.refused(this.refused);
        return;
      }
      this.events.status(
        loggedOut ? "Not saved. Log in to continue." : `Not saved. Trying again... ${errorMessage(error)}`,
      );
      await new Promise((resolve) => window.setTimeout(resolve, RETRY_MS[1]));
    }
  }

  /** Sends everything and waits until it is confirmed. */
  async flush(): Promise<boolean> {
    const deadline = Date.now() + SEND_TIMEOUT_MS;
    while (!this.blocked() && (this.unsent() || this.sending) && Date.now() < deadline) {
      await this.send();
      await new Promise((resolve) => window.setTimeout(resolve, 50));
    }
    return !this.unsent();
  }

  connect(): void {
    this.disconnect();
    if (!this.closed && this.view) {
      this.stream.connect();
    }
  }

  disconnect(): void {
    this.stream.disconnect();
  }

  private receive(event: ServerEvent): void {
    switch (event.type) {
      case "hello":
        this.stream.succeeded();
        if (event.version === this.version()) {
          this.hash = event.hash;
        }
        break;
      case "changes": {
        const skip = this.version() - event.version;
        if (skip < 0) {
          this.connect();
          return;
        }
        const fresh = event.updates.slice(skip);
        if (fresh.length > 0) {
          this.confirm(fresh.map((u) => ({ clientID: u.client_id, changes: ChangeSet.fromJSON(u.changes) })));
          this.hash = event.hash;
        }
        break;
      }
      case "reset":
        this.session = event.session;
        this.take(event.content, event.version);
        this.hash = event.hash;
        break;
      case "live_changed":
        this.events.live(event);
        return;
      case "closed":
        this.close(event.reason, event.document_id);
        return;
    }
    if (this.unsent()) {
      this.changed();
    } else {
      this.events.status("Draft saved");
    }
  }

  private close(reason: ClosedReason, documentId: string | null): void {
    if (this.closed) {
      return;
    }
    this.closed = true;
    window.clearTimeout(this.sendTimer);
    this.disconnect();
    this.events.closed(reason, documentId, this.unsent());
  }

  /** Takes the text of the server as one change from it. Unsent changes, undo and the cursor stay. */
  private take(content: string, version: number): void {
    const next = toText(content);
    // The server may have accepted the last request and restarted before it could say so.
    if (this.lastRequest) {
      const applied = this.lastRequest.reduce((text, update) => update.changes.apply(text), this.confirmed);
      if (applied.eq(next)) {
        this.confirm(this.lastRequest.map((u) => ({ clientID: u.clientID, changes: u.changes })));
      }
      this.lastRequest = null;
    }
    if (!this.confirmed.eq(next)) {
      this.confirm([{ clientID: "server", changes: difference(this.confirmed, next) }]);
    }
    this.offset = version - getSyncedVersion(this.view!.state);
  }

  /** Continues with a new draft of the same document, and adds the unsent changes to it. */
  async startNewDraft(documentId: string): Promise<void> {
    const draft = await request<DraftView>(`${this.base}/drafts`, json("POST", { document_id: documentId }));
    this.draftId = draft.draft_id;
    this.documentId = documentId;
    this.session = draft.session;
    this.lastRequest = null;
    this.refused = "";
    this.take(draft.content, draft.version);
    this.hash = draft.hash;
    this.closed = false;
    this.events.live(draft.live);
    this.connect();
    this.changed();
  }
}
