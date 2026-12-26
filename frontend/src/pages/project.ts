const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

function formatRelative(diffSeconds: number): string {
  if (diffSeconds < 5) {
    return "just now";
  }
  if (diffSeconds < 60) {
    const s = Math.floor(diffSeconds);
    return `${s} ${s === 1 ? "second" : "seconds"} ago`;
  }
  const diffMinutes = Math.floor(diffSeconds / 60);
  if (diffMinutes < 60) {
    return `${diffMinutes} ${diffMinutes === 1 ? "minute" : "minutes"} ago`;
  }
  const diffHours = Math.floor(diffMinutes / 60);
  if (diffHours < 24) {
    return `${diffHours} ${diffHours === 1 ? "hour" : "hours"} ago`;
  }
  const diffDays = Math.floor(diffHours / 24);
  if (diffDays < 30) {
    return `${diffDays} ${diffDays === 1 ? "day" : "days"} ago`;
  }
  const diffMonths = Math.floor(diffDays / 30);
  if (diffMonths < 12) {
    return `${diffMonths} ${diffMonths === 1 ? "month" : "months"} ago`;
  }
  const diffYears = Math.floor(diffDays / 365);
  return `${diffYears} ${diffYears === 1 ? "year" : "years"} ago`;
}

function formatAbsolute(date: Date): string {
  const hours24 = date.getHours();
  const period = hours24 >= 12 ? "PM" : "AM";
  const hours12 = hours24 % 12 === 0 ? 12 : hours24 % 12;
  const hh = pad2(hours12);
  const mm = pad2(date.getMinutes());
  const dd = pad2(date.getDate());
  const mmm = MONTHS[date.getMonth()] ?? "";
  const yyyy = date.getFullYear();
  return `${hh}:${mm} ${period} ${dd} ${mmm} ${yyyy}`;
}

function updateRelativeTimestamps(root: ParentNode): void {
  const nowMs = Date.now();
  root.querySelectorAll<HTMLTimeElement>("time[data-relative-time]").forEach((el) => {
    const iso = el.getAttribute("datetime");
    if (!iso) {
      return;
    }
    const date = new Date(iso);
    if (Number.isNaN(date.getTime())) {
      return;
    }
    const diffSeconds = Math.max(0, (nowMs - date.getTime()) / 1000);
    el.textContent = `${formatRelative(diffSeconds)}, ${formatAbsolute(date)}`;
  });
}

document.addEventListener("DOMContentLoaded", () => {
  updateRelativeTimestamps(document);
});

document.body?.addEventListener("htmx:afterSwap", (event: Event) => {
  const target = (event as CustomEvent<{ target?: ParentNode }>).detail?.target ?? document;
  updateRelativeTimestamps(target);
});
