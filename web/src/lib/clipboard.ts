/** Writes `value` to the clipboard; `false` when the Clipboard API is missing or refuses. */
export async function copyToClipboard(value: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(value);
      return true;
    }
  } catch {
    // Fall through: the caller offers a manual copy.
  }
  return false;
}
