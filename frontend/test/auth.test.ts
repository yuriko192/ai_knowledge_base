import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";

import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";
import { ed25519 } from "@noble/curves/ed25519.js";
import { sha256 } from "@noble/hashes/sha2.js";

import { authenticate, currentKey, deleteKey } from "../src/auth/core";
import { signedFetch } from "../src/auth/fetch";

/** The one record of IndexedDB. */
let record: unknown;

/** Calls `field` of a request once the caller has set it. */
function later<T extends object>(target: T, field: string): T {
  setImmediate(() => (target as Record<string, () => void>)[field]?.());
  return target;
}

const objectStore = {
  get: () => ({ result: record }),
  put: (value: unknown) => ({ result: (record = value) }),
  delete: () => ({ result: (record = undefined) }),
};
const database = { transaction: () => later({ objectStore: () => objectStore }, "oncomplete"), close: () => {} };

Object.assign(globalThis, {
  window: globalThis,
  location: { href: "http://192.168.0.2:6900/projects/a" },
  // Without a dialog on the page, a request that needs a login fails.
  document: { querySelector: () => null },
  indexedDB: { open: () => later({ result: database }, "onsuccess") },
});

const hex = (bytes: Uint8Array): string => Buffer.from(bytes).toString("hex");
const failure = (status: number, code: string, details?: object): Response =>
  Response.json({ error: { code, message: code, details } }, { status });

interface Sent {
  path: string;
  method: string;
  headers: Headers;
  body: Uint8Array;
}

/** Knows one session, like the server, and answers signed requests with the prepared replies. */
class Server {
  session: { keyId: string; wrapKey: Uint8Array; publicKey: Uint8Array } | null = null;
  clock = 0;
  sent: Sent[] = [];
  keyRequests = 0;
  replies: Response[] = [];

  constructor() {
    globalThis.fetch = (async (url: string, init: RequestInit) => {
      const request = new Request(new URL(url, location.href), init);
      const body = new Uint8Array(await request.arrayBuffer());
      const path = String(url).replace("http://192.168.0.2:6900", "");
      if (path === "/api/auth/session-key") {
        this.keyRequests += 1;
        return this.key();
      }
      if (path === "/api/auth/login") {
        const { public_key } = JSON.parse(new TextDecoder().decode(body)) as { public_key: string };
        this.start(Buffer.from(public_key, "base64"));
        return this.key();
      }
      this.sent.push({ path, method: request.method, headers: request.headers, body });
      return this.replies.shift() ?? Response.json({});
    }) as typeof fetch;
  }

  start(publicKey: Uint8Array): void {
    const wrapKey = crypto.getRandomValues(new Uint8Array(32));
    this.session = { keyId: `key-${Math.random()}`, wrapKey, publicKey };
  }

  private key(): Response {
    if (!this.session) {
      return failure(401, "LOGIN_REQUIRED");
    }
    const wrap_key = Buffer.from(this.session.wrapKey).toString("base64");
    return Response.json({ key_id: this.session.keyId, wrap_key, server_time: Date.now() + this.clock });
  }

  /** A login in another tab, which replaces the session and the stored key. */
  loginElsewhere(): void {
    const secret = ed25519.utils.randomSecretKey();
    this.start(ed25519.getPublicKey(secret));
    const { keyId, wrapKey } = this.session!;
    const nonce = crypto.getRandomValues(new Uint8Array(24));
    const cipher = xchacha20poly1305(wrapKey, nonce, new TextEncoder().encode(keyId));
    record = { key_id: keyId, nonce, ciphertext: cipher.encrypt(secret) };
  }

  assertSigned({ path, method, headers, body }: Sent): void {
    const { keyId, publicKey } = this.session!;
    assert.equal(headers.get("X-Key-Id"), keyId);
    assert.equal(headers.get("X-Content-SHA256"), hex(sha256(body)));
    assert.equal(Buffer.from(headers.get("X-Nonce")!, "base64").length, 16);
    const text = [
      "ak-v1",
      method,
      path,
      headers.get("X-Timestamp"),
      headers.get("X-Nonce"),
      headers.get("X-Content-SHA256"),
    ].join("\n");
    const signature = Buffer.from(headers.get("X-Signature")!, "base64");
    assert.ok(ed25519.verify(signature, new TextEncoder().encode(text), publicKey));
  }
}

let server: Server;

beforeEach(async () => {
  await deleteKey();
  server = new Server();
  await authenticate("/api/auth/login", "correct horse battery");
});

test("a request is signed with its final address and body", async () => {
  await signedFetch("/api/a b?x=ü|1#part", { method: "put", body: "text" });
  await signedFetch("/api/events");
  const [put, get] = server.sent;
  assert.equal(put.path, "/api/a%20b?x=%C3%BC|1");
  assert.equal(new TextDecoder().decode(put.body), "text");
  assert.equal(get.method, "GET");
  assert.equal(get.body.length, 0);
  server.assertSigned(put);
  server.assertSigned(get);
  assert.notEqual(put.headers.get("X-Nonce"), get.headers.get("X-Nonce"));
});

test("a form is signed with the bytes and the boundary that are sent", async () => {
  const form = new FormData();
  form.append("file", new Blob(["content"]), "a.txt");
  await signedFetch("/api/upload", { method: "POST", body: form });
  const [sent] = server.sent;
  server.assertSigned(sent);
  const boundary = /^multipart\/form-data; boundary=(.+)$/.exec(sent.headers.get("Content-Type")!)![1];
  const text = new TextDecoder().decode(sent.body);
  assert.ok(text.startsWith(`--${boundary}`) && text.includes("content"), text);
});

test("the stored key is encrypted and works after a reload", async () => {
  await signedFetch("/api/x");
  assert.equal(server.keyRequests, 0);
  const stored = record as { key_id: string; ciphertext: Uint8Array };
  // The secret has 32 bytes, and the authentication tag 16.
  assert.equal(stored.ciphertext.length, 48);

  const saved = record;
  await deleteKey();
  assert.equal(await currentKey(), null);
  record = saved;
  await signedFetch("/api/x");
  server.assertSigned(server.sent[1]);
});

test("a wrong clock is corrected once", async () => {
  server.clock = 600_000;
  const skew = (): Response => failure(403, "CLOCK_SKEW", { server_time: Date.now() + server.clock });
  server.replies = [skew()];
  assert.equal((await signedFetch("/api/x")).status, 200);
  assert.equal(server.sent.length, 2);
  server.assertSigned(server.sent[1]);
  const difference = Number(server.sent[1].headers.get("X-Timestamp")) - Date.now();
  assert.ok(Math.abs(difference - 600_000) < 5_000, String(difference));

  server.sent = [];
  server.replies = [skew(), skew()];
  assert.equal((await signedFetch("/api/x")).status, 403);
  assert.equal(server.sent.length, 2);
});

test("a login in another tab is noticed", async () => {
  server.loginElsewhere();
  assert.equal((await signedFetch("/api/x")).status, 200);
  assert.equal(server.keyRequests, 1);
  server.assertSigned(server.sent[0]);
});

test("a refused signature loads the key again and signs once more", async () => {
  server.replies = [failure(403, "INVALID_SIGNATURE")];
  assert.equal((await signedFetch("/api/x")).status, 200);
  assert.equal(server.keyRequests, 1);
  assert.equal(server.sent.length, 2);
  server.assertSigned(server.sent[1]);
  assert.notEqual(server.sent[0].headers.get("X-Nonce"), server.sent[1].headers.get("X-Nonce"));
});

test("without a session the request fails as logged out", async () => {
  server.session = null;
  server.replies = [failure(401, "LOGIN_REQUIRED")];
  const response = await signedFetch("/api/x");
  assert.equal(response.status, 401);
  const { error } = (await response.json()) as { error: { code: string } };
  assert.equal(error.code, "LOGIN_REQUIRED");
  assert.equal(server.sent.length, 1);
});

test("a wrong current password is not a lost session", async () => {
  server.replies = [failure(401, "WRONG_PASSWORD")];
  const response = await signedFetch("/api/auth/password", { method: "PUT", body: "{}" });
  const { error } = (await response.json()) as { error: { code: string } };
  assert.equal(error.code, "WRONG_PASSWORD");
  assert.equal(server.sent.length, 1);
});
