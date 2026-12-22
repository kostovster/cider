import type { KeyboardEvent } from "react";

/** A button's `onKeyDown` that lets a new press of Enter through, never one held down. */
export function ignoreHeldEnter(event: KeyboardEvent): void {
  if (event.key === "Enter" && event.repeat) {
    event.preventDefault();
  }
}
