// The pages for import, merging and publishing.

document.addEventListener("click", (event: MouseEvent) => {
  const button = (event.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-copy]");
  const source = button && document.getElementById(button.dataset.copy!);
  if (!button || !(source instanceof HTMLTextAreaElement)) {
    return;
  }
  const label = button.textContent;
  const done = (text: string): void => {
    button.textContent = text;
    window.setTimeout(() => {
      button.textContent = label;
    }, 2000);
  };
  // Without https, a browser offers the clipboard only on localhost.
  if (!navigator.clipboard) {
    source.select();
    done("Press Ctrl+C or Cmd+C");
    return;
  }
  navigator.clipboard.writeText(source.value).then(
    () => done("Copied"),
    () => {
      source.select();
      done("Press Ctrl+C or Cmd+C");
    },
  );
});

// The folder from which the user opened the import.
document.addEventListener("htmx:afterSwap", (event: Event) => {
  const result = event.target as HTMLElement;
  const location = result.querySelector<HTMLSelectElement>("[data-import-location]");
  if (location && result.dataset.subproject) {
    location.value = result.dataset.subproject;
  }
});
