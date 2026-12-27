// Signs the requests of HTMX.

import { currentKey, forgetKey, setServerTime, signature, target } from "./core";
import { loggedIn, requireLogin } from "./dialog";

async function signAndSend(
  xhr: XMLHttpRequest,
  send: XMLHttpRequest["send"],
  method: string,
  path: string,
  body: Document | XMLHttpRequestBodyInit | null | undefined,
): Promise<void> {
  let bytes: Uint8Array<ArrayBuffer> | null = null;
  try {
    const packed = new Response(body as BodyInit | null | undefined);
    bytes = new Uint8Array(await packed.arrayBuffer());
    const key = await currentKey();
    if (xhr.readyState !== XMLHttpRequest.OPENED) {
      return;
    }
    if (body instanceof FormData) {
      xhr.setRequestHeader("Content-Type", packed.headers.get("Content-Type")!);
    }
    // Without a key the server answers 401, which opens the login.
    if (key) {
      for (const [name, value] of signature(key, method.toUpperCase(), target(path).signed, bytes)) {
        xhr.setRequestHeader(name, value);
      }
    }
  } catch {
    // Sent unsigned, so that HTMX reports the failure.
  }
  if (xhr.readyState === XMLHttpRequest.OPENED) {
    send.call(xhr, body == null ? null : bytes);
  }
}

interface BeforeSend {
  xhr: XMLHttpRequest;
  pathInfo: { finalRequestPath: string };
  requestConfig: { verb: string };
}

export function initHtmxSigning(): void {
  // Only here are the address and the body final and can headers still be set.
  document.addEventListener("htmx:beforeSend", (event: Event) => {
    const { xhr, pathInfo, requestConfig } = (event as CustomEvent<BeforeSend>).detail;
    const { send, abort } = xhr;
    let sent = false;
    let aborted = false;
    // An unsent `xhr` stays `OPENED` after `abort` and fires no event, which HTMX waits for.
    xhr.abort = () => {
      abort.call(xhr);
      if (!sent && !aborted) {
        aborted = true;
        xhr.dispatchEvent(new ProgressEvent("abort"));
      }
    };
    const sendUnlessAborted: XMLHttpRequest["send"] = (bytes) => {
      if (!aborted) {
        sent = true;
        send.call(xhr, bytes);
      }
    };
    xhr.send = (body) => void signAndSend(xhr, sendUnlessAborted, requestConfig.verb, pathInfo.finalRequestPath, body);
  });

  // A request cannot be sent twice, so the user clicks again after the login.
  document.addEventListener("htmx:afterRequest", (event: Event) => {
    const { xhr } = (event as CustomEvent<{ xhr: XMLHttpRequest }>).detail;
    if (xhr.status >= 200 && xhr.status < 300) {
      loggedIn();
      return;
    }
    if (xhr.status !== 401 && xhr.status !== 403) {
      return;
    }
    let error: { code?: string; details?: { server_time?: number } } | undefined;
    try {
      error = (JSON.parse(xhr.responseText) as { error?: typeof error }).error;
    } catch {
      return;
    }
    if (error?.code === "CLOCK_SKEW" && error.details?.server_time) {
      setServerTime(error.details.server_time);
    } else if (error?.code === "LOGIN_REQUIRED" || error?.code === "INVALID_SIGNATURE") {
      forgetKey();
      if (error.code === "LOGIN_REQUIRED") {
        void requireLogin();
      }
    }
  });
}
