// Log Out and Lock Vault.

import { deleteKey, readFailure } from "./core";
import { signedFetch } from "./fetch";

async function leave(path: string, failed: (message: string) => void): Promise<void> {
  // An editor adds its last changes here.
  const waits: Promise<unknown>[] = [];
  window.dispatchEvent(new CustomEvent("ak:before-logout", { detail: waits }));
  await Promise.allSettled(waits);
  try {
    const response = await signedFetch(path, { method: "POST" });
    if (!response.ok) {
      failed((await readFailure(response)).message);
      return;
    }
    await deleteKey();
    window.location.assign("/login");
  } catch {
    failed("Could not reach the server.");
  }
}

export function initAccountMenu(failed: (message: string) => void): void {
  const lockDialog = document.querySelector<HTMLDialogElement>("[data-lock-dialog]");
  lockDialog?.addEventListener("close", () => {
    if (lockDialog.returnValue === "lock") {
      void leave("/api/auth/lock", failed);
    }
  });
  document.addEventListener("click", (event: MouseEvent) => {
    const clicked = event.target as HTMLElement | null;
    if (clicked?.closest("[data-logout]")) {
      void leave("/api/auth/logout", failed);
    } else if (clicked?.closest("[data-lock-vault]") && lockDialog) {
      // Escape closes without setting a value, so the last one must not remain.
      lockDialog.returnValue = "";
      lockDialog.showModal();
    }
  });
}
