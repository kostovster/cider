import { useEffect, useRef } from "react";

import type { Neighbours } from "@/routes/admin/library/review-selection";

function isTyping(target: EventTarget | null): boolean {
  return (
    target instanceof HTMLElement &&
    (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))
  );
}

interface ReviewKeys extends Neighbours {
  skip: () => void;
  adopt: () => void;
}

/** K and J move, S skips and A adopts, unless a field has the focus or a modifier is held. */
export function useReviewKeys(keys: ReviewKeys): void {
  const latest = useRef(keys);
  latest.current = keys;
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      const held = event.metaKey || event.ctrlKey || event.altKey || event.shiftKey;
      if (held || isTyping(event.target)) return;
      const { previous, next, skip, adopt } = latest.current;
      const actions: Record<string, (() => void) | null> = {
        k: previous,
        j: next,
        s: skip,
        a: adopt,
      };
      const action = actions[event.key.toLowerCase()];
      if (!action) return;
      event.preventDefault();
      action();
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);
}
