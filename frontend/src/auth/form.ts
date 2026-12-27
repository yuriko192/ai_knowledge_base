// What the forms with a password have in common.

import { AuthError } from "./core";

/** Disables the button for as long as the server refuses further attempts. */
function countdown(button: HTMLButtonElement, seconds: number): void {
  const label = button.textContent;
  let left = seconds;
  const tick = (): void => {
    if (left <= 0) {
      button.textContent = label;
      button.disabled = false;
      return;
    }
    button.textContent = `Wait ${left} s`;
    left -= 1;
    window.setTimeout(tick, 1000);
  };
  tick();
}

/** Runs a submit, shows why it failed, and returns whether it worked. */
export async function submit(form: HTMLFormElement, action: () => Promise<void>): Promise<boolean> {
  const errorBox = form.querySelector<HTMLElement>("[data-auth-error], [data-settings-error]")!;
  const button = form.querySelector<HTMLButtonElement>("button[type=submit]")!;
  errorBox.hidden = true;
  button.disabled = true;
  try {
    await action();
    button.disabled = false;
    return true;
  } catch (error) {
    errorBox.textContent = error instanceof Error ? error.message : "Could not reach the server.";
    errorBox.hidden = false;
    if (error instanceof AuthError && error.failure.retryAfter) {
      countdown(button, error.failure.retryAfter);
    } else {
      button.disabled = false;
    }
    return false;
  }
}

export const value = (form: HTMLFormElement, name: string): string =>
  (form.elements.namedItem(name) as HTMLInputElement).value;
