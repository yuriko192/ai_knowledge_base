import assert from "node:assert/strict";
import { beforeEach, mock, test } from "node:test";

import { LineStream, RETRY_MS } from "../src/stream";

const page = { hidden: false };
Object.assign(globalThis, { document: page, window: globalThis });

/** One request whose response the test sends piece by piece. */
class Server {
  requests: string[] = [];
  private body!: ReadableStreamDefaultController<Uint8Array>;
  status = 200;

  constructor() {
    globalThis.fetch = ((url: string, init: RequestInit) => {
      this.requests.push(url);
      const stream = new ReadableStream<Uint8Array>({
        start: (controller) => {
          this.body = controller;
          init.signal?.addEventListener("abort", () => controller.error(new Error("aborted")));
        },
      });
      return Promise.resolve(new Response(stream, { status: this.status }));
    }) as typeof fetch;
  }

  send(text: string): void {
    this.body.enqueue(new TextEncoder().encode(text));
  }

  end(): void {
    this.body.close();
  }
}

/** Lets the pending promises and stream reads run. Only `setTimeout` is mocked. */
async function settle(): Promise<void> {
  for (let i = 0; i < 20; i += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
}

function open(): { stream: LineStream; seen: string[] } {
  const seen: string[] = [];
  const stream = new LineStream(() => `/s?${seen.length}`, {
    line: (text) => seen.push(text),
    response: (status) => seen.push(`status ${status}`),
    lost: () => seen.push("lost"),
  });
  stream.connect();
  return { stream, seen };
}

let server: Server;

beforeEach(() => {
  mock.timers.reset();
  mock.timers.enable({ apis: ["setTimeout"] });
  page.hidden = false;
  server = new Server();
});

test("a line is reported once it is complete, and heartbeats are not", async () => {
  const { stream, seen } = open();
  await settle();
  server.send('{"a":');
  await settle();
  assert.deepEqual(seen, ["status 200"]);
  server.send('1}\n\n{"b":2}\n');
  await settle();
  assert.deepEqual(seen, ["status 200", '{"a":1}', '{"b":2}']);
  stream.disconnect();
});

test("a lost stream is opened again, after longer waits until it succeeds", async () => {
  const { stream } = open();
  for (const wait of [...RETRY_MS, RETRY_MS[RETRY_MS.length - 1]]) {
    const before = server.requests.length;
    await settle();
    server.end();
    await settle();
    mock.timers.tick(wait - 1);
    assert.equal(server.requests.length, before);
    mock.timers.tick(1);
    assert.equal(server.requests.length, before + 1);
  }
  await settle();
  stream.succeeded();
  const before = server.requests.length;
  server.end();
  await settle();
  mock.timers.tick(RETRY_MS[0]);
  assert.equal(server.requests.length, before + 1);
  stream.disconnect();
});

test("each request asks for the address again", async () => {
  const { stream, seen } = open();
  await settle();
  server.end();
  await settle();
  assert.deepEqual(seen, ["status 200", "lost"]);
  mock.timers.tick(RETRY_MS[0]);
  assert.deepEqual(server.requests, ["/s?0", "/s?2"]);
  stream.disconnect();
});

test("a failed response is reported and tried again", async () => {
  server.status = 404;
  const { stream, seen } = open();
  await settle();
  assert.deepEqual(seen, ["status 404", "lost"]);
  assert.equal(stream.open, true);
  stream.disconnect();
});

test("a silent stream counts as lost, and a heartbeat keeps it open", async () => {
  const { stream, seen } = open();
  await settle();
  mock.timers.tick(39_000);
  server.send("\n");
  await settle();
  mock.timers.tick(39_000);
  await settle();
  assert.deepEqual(seen, ["status 200"]);
  mock.timers.tick(1_000);
  await settle();
  assert.deepEqual(seen, ["status 200", "lost"]);
  stream.disconnect();
});

test("a closed stream reports nothing and is not opened again", async () => {
  const { stream, seen } = open();
  await settle();
  stream.disconnect();
  await settle();
  mock.timers.tick(60_000);
  assert.equal(stream.open, false);
  assert.deepEqual(seen, ["status 200"]);
  assert.equal(server.requests.length, 1);
});

test("a hidden tab opens no stream", () => {
  page.hidden = true;
  const { stream } = open();
  assert.equal(stream.open, false);
  assert.equal(server.requests.length, 0);
});
