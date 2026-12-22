import type { MouseEvent } from "react";

const PRIMARY_BUTTON = 0;

/** Whether a click opens a link in this tab, not in another tab or window by a key or button. */
export function isPlainClick({ button, metaKey, ctrlKey, shiftKey, altKey }: MouseEvent): boolean {
  return button === PRIMARY_BUTTON && !metaKey && !ctrlKey && !shiftKey && !altKey;
}
