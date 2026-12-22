import { useLayoutEffect, useRef, type RefObject } from "react";
import { useLocation } from "react-router";

// By the history entry's key: the browser puts back only the page's own scroll.
const leftAt = new Map<string, number>();

/**
 * The ref of a row that scrolls sideways: on a page gone back to, the row stands where it was
 * left.
 */
export function useKeptSideScroll<T extends HTMLElement>(): RefObject<T | null> {
  const { key } = useLocation();
  const row = useRef<T>(null);

  useLayoutEffect(() => {
    const element = row.current;
    if (element === null) {
      return;
    }
    const kept = leftAt.get(key);
    if (kept !== undefined) {
      element.scrollLeft = kept;
    }
    const note = () => {
      leftAt.set(key, element.scrollLeft);
    };
    note();
    element.addEventListener("scroll", note, { passive: true });
    return () => element.removeEventListener("scroll", note);
  }, [key]);

  return row;
}
