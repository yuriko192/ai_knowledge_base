export function initPasswordReveal(): void {
  const set = (button: Element, shown: boolean): void => {
    button.parentElement!.querySelector("input")!.type = shown ? "text" : "password";
    button.setAttribute("aria-pressed", String(shown));
  };
  document.addEventListener("click", (event) => {
    const button = event.target instanceof Element ? event.target.closest("[data-reveal-password]") : null;
    if (button) {
      set(button, button.getAttribute("aria-pressed") !== "true");
    }
  });
  // A dialog that opens again must not show the next password. `close` does not bubble.
  document.addEventListener(
    "close",
    (event) => (event.target as Element).querySelectorAll("[data-reveal-password]").forEach((b) => set(b, false)),
    true,
  );
}
