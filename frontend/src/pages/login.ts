// The pages `/login` and `/setup`.

import { authenticate, currentKey } from "../auth/core";
import { submit, value } from "../auth/form";
import { initPasswordReveal } from "../auth/reveal";

document.addEventListener("DOMContentLoaded", () => {
  initPasswordReveal();
  const form = document.querySelector<HTMLFormElement>("[data-auth-form]");
  if (!form) {
    return;
  }
  const setup = form.dataset.authForm === "setup";
  const next = form.dataset.next ?? "/";

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    void submit(form, async () => {
      const password = value(form, "password");
      if (setup && password !== value(form, "repeat")) {
        throw new Error("The passwords are not the same.");
      }
      await authenticate(setup ? "/api/auth/setup" : "/api/auth/login", password);
      window.location.replace(next);
    });
  });

  // A link from another app arrives without the cookie, but this request has it.
  if (!setup) {
    currentKey()
      .then((key) => {
        if (key) {
          window.location.replace(next);
        }
      })
      .catch((error: unknown) => {
        const errorBox = form.querySelector<HTMLElement>("[data-auth-error]")!;
        errorBox.textContent = error instanceof Error ? error.message : "Could not reach the server.";
        errorBox.hidden = false;
      });
  }
});
