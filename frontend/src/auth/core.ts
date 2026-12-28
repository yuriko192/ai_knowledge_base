// The signing key of this browser. It is stored encrypted, and only the server has the key for that.

import { xchacha20poly1305 } from "@noble/ciphers/chacha.js";
import { ed25519 } from "@noble/curves/ed25519.js";
import { sha256 } from "@noble/hashes/sha2.js";

export interface Failure {
  status: number;
  message: string;
  code?: string;
  retryAfter?: number;
  serverTime?: number;
}

export class AuthError extends Error {
  constructor(readonly failure: Failure) {
    super(failure.message);
  }
}

export async function readFailure(response: Response): Promise<Failure> {
  const failure: Failure = {
    status: response.status,
    message: `Request failed (${response.status})`,
    retryAfter: Number(response.headers.get("Retry-After")) || undefined,
  };
  try {
    const { error } = (await response.json()) as {
      error?: { code?: string; message?: string; details?: { server_time?: number } };
    };
    failure.code = error?.code;
    failure.message = error?.message ?? failure.message;
    failure.serverTime = error?.details?.server_time;
  } catch {
    // The body is not from the app.
  }
  return failure;
}

export interface Key {
  id: string;
  secret: Uint8Array;
}

interface Stored {
  key_id: string;
  nonce: Uint8Array;
  ciphertext: Uint8Array;
}

interface KeyReply {
  key_id: string;
  wrap_key: string;
  server_time: number;
}

const STORE = "keys";
const RECORD = "signing";
const NO_STORAGE = "This browser window cannot store data (IndexedDB), such as some private windows.";

const toBase64 = (bytes: Uint8Array): string => btoa(String.fromCharCode(...bytes));
const fromBase64 = (text: string): Uint8Array => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
const utf8 = (text: string): Uint8Array => new TextEncoder().encode(text);

async function transaction<T>(mode: IDBTransactionMode, run: (store: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  let database: IDBDatabase;
  try {
    database = await new Promise((resolve, reject) => {
      // The former name of the app, kept so that signed-in browsers keep their key.
      const open = indexedDB.open("ai_knowledge_auth", 1);
      open.onupgradeneeded = () => open.result.createObjectStore(STORE);
      open.onsuccess = () => resolve(open.result);
      open.onerror = () => reject(open.error);
    });
  } catch {
    throw new Error(NO_STORAGE);
  }
  try {
    return await new Promise((resolve, reject) => {
      const action = database.transaction(STORE, mode);
      const request = run(action.objectStore(STORE));
      action.oncomplete = () => resolve(request.result);
      action.onerror = () => reject(action.error);
      action.onabort = () => reject(action.error);
    });
  } finally {
    database.close();
  }
}

const readStored = (): Promise<Stored | undefined> =>
  transaction<Stored | undefined>("readonly", (store) => store.get(RECORD));

let cached: Key | null = null;
let loading: Promise<Key | null> | null = null;
// The clock of this device can be wrong.
let clockOffset = 0;

export function setServerTime(milliseconds: number): void {
  clockOffset = milliseconds - Date.now();
}

async function load(): Promise<Key | null> {
  const response = await fetch("/api/auth/session-key", { method: "POST" });
  if (response.status === 401) {
    return null;
  }
  if (!response.ok) {
    throw new AuthError(await readFailure(response));
  }
  const reply = (await response.json()) as KeyReply;
  setServerTime(reply.server_time);
  const stored = await readStored();
  if (!stored || stored.key_id !== reply.key_id) {
    return null;
  }
  const cipher = xchacha20poly1305(fromBase64(reply.wrap_key), stored.nonce, utf8(reply.key_id));
  cached = { id: reply.key_id, secret: cipher.decrypt(stored.ciphertext) };
  return cached;
}

/** `null` if this browser is not logged in. */
export async function currentKey(): Promise<Key | null> {
  // Another tab may have logged in again, which replaces the stored key.
  if (cached && (await readStored())?.key_id === cached.id) {
    return cached;
  }
  cached = null;
  loading ??= load().finally(() => {
    loading = null;
  });
  return loading;
}

export function forgetKey(): void {
  cached = null;
}

export async function deleteKey(): Promise<void> {
  cached = null;
  await transaction("readwrite", (store) => store.delete(RECORD));
}

/** Logs in or sets the first password. */
export async function authenticate(path: "/api/auth/login" | "/api/auth/setup", password: string): Promise<void> {
  // Checked first, because a login ends the previous session of this browser.
  await readStored();
  const secret = ed25519.utils.randomSecretKey();
  const response = await fetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ password, public_key: toBase64(ed25519.getPublicKey(secret)) }),
  });
  if (!response.ok) {
    throw new AuthError(await readFailure(response));
  }
  const reply = (await response.json()) as KeyReply;
  setServerTime(reply.server_time);
  const nonce = crypto.getRandomValues(new Uint8Array(24));
  const cipher = xchacha20poly1305(fromBase64(reply.wrap_key), nonce, utf8(reply.key_id));
  const stored: Stored = { key_id: reply.key_id, nonce, ciphertext: cipher.encrypt(secret) };
  await transaction("readwrite", (store) => store.put(stored, RECORD));
  cached = { id: reply.key_id, secret };
}

/** The headers of one attempt. `target` is the path and query exactly as sent. */
export function signature(key: Key, method: string, target: string, body: Uint8Array): [string, string][] {
  const timestamp = String(Date.now() + clockOffset);
  const nonce = toBase64(crypto.getRandomValues(new Uint8Array(16)));
  const hash = Array.from(sha256(body), (byte) => byte.toString(16).padStart(2, "0")).join("");
  const text = ["ak-v1", method, target, timestamp, nonce, hash].join("\n");
  return [
    ["X-Key-Id", key.id],
    ["X-Timestamp", timestamp],
    ["X-Nonce", nonce],
    ["X-Content-SHA256", hash],
    ["X-Signature", toBase64(ed25519.sign(utf8(text), key.secret))],
  ];
}

/** The absolute URL and the part of it that is signed. */
export function target(url: string): { href: string; signed: string } {
  const parsed = new URL(url, window.location.href);
  parsed.hash = "";
  return { href: parsed.href, signed: parsed.href.slice(parsed.origin.length) };
}
