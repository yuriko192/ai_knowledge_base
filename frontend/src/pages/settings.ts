// The settings page: the password, the Ollama address and the Confluence profiles.

import { AuthError, readFailure } from "../auth/core";
import { submit, value } from "../auth/form";
import { apiFetch } from "../auth/request";

async function send(url: string, method: string, body?: unknown): Promise<void> {
  const response = await apiFetch(url, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) {
    throw new AuthError(await readFailure(response));
  }
}

const profileUrl = (name: string): string => `/api/settings/confluence/profiles/${encodeURIComponent(name)}`;

function changePassword(form: HTMLFormElement): void {
  const done = form.querySelector<HTMLElement>("[data-password-done]")!;
  done.hidden = true;
  void submit(form, async () => {
    const newPassword = value(form, "new_password");
    if (newPassword !== value(form, "repeat_password")) {
      throw new Error("The new passwords are not the same.");
    }
    await send("/api/auth/password", "PUT", {
      current_password: value(form, "current_password"),
      new_password: newPassword,
    });
    form.reset();
    done.hidden = false;
  });
}

function saveOllamaUrl(form: HTMLFormElement): void {
  void submit(form, async () => {
    await send("/api/settings/embeddings", "PUT", { base_url: value(form, "ollama_url") });
    window.location.reload();
  });
}

function showDone(form: HTMLFormElement, text: string): void {
  const done = form.querySelector<HTMLElement>("[data-profile-done]")!;
  done.textContent = text;
  done.hidden = text === "";
}

async function testProfile(form: HTMLFormElement, name: string): Promise<void> {
  showDone(form, `Testing the connection of "${name}"...`);
  try {
    await send(`${profileUrl(name)}/test`, "POST");
    showDone(form, `The connection of "${name}" works.`);
  } catch (error) {
    showDone(form, "");
    throw error;
  }
}

function saveProfile(form: HTMLFormElement): void {
  void submit(form, async () => {
    const name = value(form, "name").trim();
    await send(profileUrl(name), "PUT", {
      previous_name: value(form, "previous_name"),
      base_url: value(form, "base_url"),
      email: value(form, "email"),
      api_token: value(form, "api_token"),
    });
    // The page stays if the test fails, and a second save must not rename again.
    (form.elements.namedItem("previous_name") as HTMLInputElement).value = "";
    // A profile that does not work is saved too, so the test only tells.
    try {
      await testProfile(form, name);
    } catch (error) {
      const reason = error instanceof Error ? error.message : "Could not reach the server.";
      throw new Error(`The profile is saved, but the connection does not work: ${reason}`);
    }
    window.location.reload();
  });
}

// A live update can replace the forms and the buttons, so nothing is bound to them directly.
document.addEventListener("submit", (event: SubmitEvent) => {
  const form = event.target as HTMLFormElement;
  const handle = form.matches("[data-password-form]")
    ? changePassword
    : form.matches("[data-profile-form]")
      ? saveProfile
      : form.matches("[data-ollama-form]")
        ? saveOllamaUrl
        : null;
  if (handle) {
    event.preventDefault();
    handle(form);
  }
});

document.addEventListener("click", (event: MouseEvent) => {
  const clicked = event.target as HTMLElement | null;
  const profileForm = document.querySelector<HTMLFormElement>("[data-profile-form]");
  if (!profileForm) {
    return;
  }
  const fill = (name: string, text: string): void => {
    (profileForm.elements.namedItem(name) as HTMLInputElement).value = text;
  };
  const edit = clicked?.closest<HTMLElement>("[data-profile-edit]");
  if (edit) {
    fill("previous_name", edit.dataset.profileEdit!);
    fill("name", edit.dataset.profileEdit!);
    fill("base_url", edit.dataset.baseUrl!);
    fill("email", edit.dataset.email!);
    fill("api_token", "");
  }
  const test = clicked?.closest<HTMLElement>("[data-profile-test]")?.dataset.profileTest;
  if (test) {
    void submit(profileForm, () => testProfile(profileForm, test));
  }
  const remove = clicked?.closest<HTMLElement>("[data-profile-delete]")?.dataset.profileDelete;
  if (remove && window.confirm(`Delete the profile "${remove}"?`)) {
    void submit(profileForm, async () => {
      await send(profileUrl(remove), "DELETE");
      window.location.reload();
    });
  }
});
