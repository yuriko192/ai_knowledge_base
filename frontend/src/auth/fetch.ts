// `fetch` for the routes under `/api/`, which need a signature.

import { currentKey, forgetKey, readFailure, setServerTime, signature, target } from "./core";
import { loggedIn, requireLogin } from "./dialog";

const loggedOutResponse = (): Response =>
  new Response(JSON.stringify({ error: { code: "LOGIN_REQUIRED", message: "Log in to continue." } }), {
    status: 401,
    headers: { "Content-Type": "application/json" },
  });

export async function signedFetch(url: string, init: RequestInit = {}): Promise<Response> {
  const { href, signed } = target(url);
  const method = (init.method ?? "GET").toUpperCase();
  const headers = new Headers(init.headers);
  // The bytes of a form are not known before this, and its `Content-Type` holds the boundary.
  const packed = new Response(init.body);
  const type = packed.headers.get("Content-Type");
  if (type && !headers.has("Content-Type")) {
    headers.set("Content-Type", type);
  }
  const body = new Uint8Array(await packed.arrayBuffer());

  let reloaded = false;
  let corrected = false;
  let asked = false;
  for (;;) {
    const key = await currentKey();
    if (key) {
      for (const [name, value] of signature(key, method, signed, body)) {
        headers.set(name, value);
      }
      const response = await fetch(href, { ...init, method, headers, body: init.body == null ? undefined : body });
      if (response.status !== 401 && response.status !== 403) {
        loggedIn();
        return response;
      }
      const failure = await readFailure(response.clone());
      if (failure.code === "CLOCK_SKEW" && failure.serverTime && !corrected) {
        setServerTime(failure.serverTime);
        corrected = true;
        continue;
      }
      if (failure.code !== "INVALID_SIGNATURE" && failure.code !== "LOGIN_REQUIRED") {
        return response;
      }
      if (!reloaded) {
        forgetKey();
        reloaded = true;
        continue;
      }
    }
    if (!asked && (await requireLogin())) {
      asked = true;
      continue;
    }
    return loggedOutResponse();
  }
}
