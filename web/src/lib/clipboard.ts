/** Whether the page may write to the clipboard; a page opened over plain HTTP may not. */
export function canCopy(): boolean {
  // eslint-disable-next-line @typescript-eslint/no-unnecessary-condition -- the DOM types say it is always there; over plain HTTP the browser leaves it out
  return typeof navigator.clipboard?.writeText === "function";
}

/** Writes `value` to the clipboard; `false` when the Clipboard API is missing or refuses. */
export async function copyToClipboard(value: string): Promise<boolean> {
  if (!canCopy()) {
    return false;
  }
  try {
    await navigator.clipboard.writeText(value);
    return true;
  } catch {
    return false;
  }
}
