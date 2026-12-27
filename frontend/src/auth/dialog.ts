// The login above an open page. The page is not redirected, because it may hold unsaved text.

import { AuthError, authenticate } from "./core";
import { submit, value } from "./form";
import { initPasswordReveal } from "./reveal";

let pending: Promise<boolean> | null = null;
let finish: ((loggedIn: boolean) => void) | null = null;
// Closed without a login, so that text can be copied. It does not open again by itself.
let dismissed = false;

const dialog = (): HTMLDialogElement | null => document.querySelector("[data-login-dialog]");

function restore(): void {
  dismissed = false;
  document.querySelector("[data-login-bar]")?.remove();
  window.dispatchEvent(new Event("ak:logged-in"));
}

/** For a request that worked, which can be after a login in another tab. */
export function loggedIn(): void {
  if (dismissed) {
    restore();
  }
}

function showBar(): void {
  const bar = document.createElement("div");
  bar.className = "live-bar";
  bar.dataset.loginBar = "";
  bar.setAttribute("role", "status");
  const text = document.createElement("span");
  text.textContent = "You are logged out.";
  const button = document.createElement("button");
  button.type = "button";
  button.className = "btn btn-sm";
  button.textContent = "Log In";
  button.addEventListener("click", () => {
    dismissed = false;
    void requireLogin();
  });
  bar.append(text, button);
  document.querySelector(".main-content")?.prepend(bar);
}

/** All requests of a page share one dialog. Resolves to whether the user logged in. */
export function requireLogin(): Promise<boolean> {
  const element = dialog();
  if (dismissed || !element) {
    return Promise.resolve(false);
  }
  if (!pending) {
    pending = new Promise((resolve) => {
      finish = (success) => {
        finish = null;
        pending = null;
        if (success) {
          restore();
        } else {
          dismissed = true;
          showBar();
        }
        resolve(success);
      };
    });
    document.querySelector("[data-login-bar]")?.remove();
    element.showModal();
    window.dispatchEvent(new Event("ak:logged-out"));
  }
  return pending;
}

export function initLoginDialog(): void {
  initPasswordReveal();
  const element = dialog();
  const form = element?.querySelector<HTMLFormElement>("[data-login-form]");
  if (!element || !form) {
    return;
  }
  const password = form.querySelector<HTMLInputElement>("input")!;
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    void submit(form, async () => {
      try {
        await authenticate("/api/auth/login", value(form, password.name));
      } catch (error) {
        if (error instanceof AuthError && error.failure.code === "SETUP_REQUIRED") {
          form.querySelector<HTMLElement>("[data-login-setup]")!.hidden = false;
        }
        throw error;
      }
    }).then((success) => {
      if (success) {
        finish?.(true);
        element.close();
      }
    });
  });
  form.querySelector("[data-login-close]")!.addEventListener("click", () => element.close());
  element.addEventListener("close", () => {
    password.value = "";
    finish?.(false);
  });
}
