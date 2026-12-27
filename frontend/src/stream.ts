// A response that stays open and sends one line at a time, and is opened again when it ends.

import { apiFetch } from "./auth/request";

const SILENCE_MS = 40000;
export const RETRY_MS = [1000, 2000, 5000, 10000];

export interface StreamEvents {
  line(text: string): void;
  /** Called with every response, before its lines are read. */
  response(status: number): void;
  /** The connection was lost, and it is opened again after a moment. */
  lost(): void;
}

export class LineStream {
  private controller: AbortController | null = null;
  private retry = 0;
  private reconnectTimer: number | undefined;

  constructor(
    private readonly url: () => string,
    private readonly events: StreamEvents,
  ) {}

  get open(): boolean {
    return this.controller !== null;
  }

  /** A hidden tab has no stream, because a browser allows few connections. */
  connect(): void {
    this.disconnect();
    if (document.hidden) {
      return;
    }
    const controller = new AbortController();
    this.controller = controller;
    void this.read(controller);
  }

  disconnect(): void {
    window.clearTimeout(this.reconnectTimer);
    this.controller?.abort();
    this.controller = null;
  }

  /** Call once the server answers, so that the next reconnect is quick again. */
  succeeded(): void {
    this.retry = 0;
  }

  private async read(controller: AbortController): Promise<void> {
    let silence: number | undefined;
    const alive = (): void => {
      window.clearTimeout(silence);
      silence = window.setTimeout(() => controller.abort(), SILENCE_MS);
    };
    try {
      alive();
      const response = await apiFetch(this.url(), { signal: controller.signal });
      if (this.controller === controller) {
        this.events.response(response.status);
      }
      if (!response.ok || !response.body) {
        throw new Error(response.statusText);
      }
      const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
      let buffer = "";
      for (;;) {
        const { done, value } = await reader.read();
        if (done || this.controller !== controller) {
          break;
        }
        alive();
        buffer += value;
        const lines = buffer.split("\n");
        buffer = lines.pop() ?? "";
        for (const line of lines) {
          if (line && this.controller === controller) {
            this.events.line(line);
          }
        }
      }
    } catch {
      // Connected again below.
    }
    window.clearTimeout(silence);
    // Not if it was closed or replaced meanwhile.
    if (this.controller === controller) {
      this.events.lost();
      const wait = RETRY_MS[Math.min(this.retry, RETRY_MS.length - 1)];
      this.retry += 1;
      this.reconnectTimer = window.setTimeout(() => this.connect(), wait);
    }
  }
}
