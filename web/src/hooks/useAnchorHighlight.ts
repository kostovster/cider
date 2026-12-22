import { useEffect } from "react";
import { useQueryClient, type Query, type QueryClient } from "@tanstack/react-query";
import { useLocation } from "react-router";
import { toast } from "sonner";

import { useArrival } from "@/components/primitives/trail-context";

const WAIT_FOR_ANCHOR_MS = 2000;
const HIGHLIGHT_MS = 1600;

function isFirstAttempt(query: Query): boolean {
  return query.state.fetchFailureCount === 0;
}

function revealWhenSettled({
  id,
  queryClient,
  reveal,
}: {
  id: string;
  queryClient: QueryClient;
  reveal: (target: HTMLElement) => void;
}): () => void {
  let frame = 0;
  const giveUp = setTimeout(() => {
    cancelAnimationFrame(frame);
    // A background tab pauses animation frames but not timers, so look once more.
    const target = document.getElementById(id);
    if (target) {
      reveal(target);
      return;
    }
    toast.error("That setting isn't on this page");
  }, WAIT_FOR_ANCHOR_MS);

  // A fetch that just ended has not rendered yet, and a form takes its data in an
  // effect, so the page counts as settled only after a whole quiet frame.
  let quietBefore = false;
  const poll = () => {
    // A query that already failed this fetch is retrying, or waiting to, and its
    // outcome comes after the retry delay, so the page does not wait on it.
    const quiet = queryClient.isFetching({ predicate: isFirstAttempt }) === 0;
    const target = document.getElementById(id);
    if (!target || !quiet || !quietBefore) {
      quietBefore = quiet;
      frame = requestAnimationFrame(poll);
      return;
    }
    clearTimeout(giveUp);
    reveal(target);
  };
  poll();

  return () => {
    cancelAnimationFrame(frame);
    clearTimeout(giveUp);
  };
}

/**
 * Brings the element named by the URL hash into view on every navigation to it,
 * but for a page gone back to, which stands where it was left: scrolls it to the
 * top, focuses it and marks it `data-highlighted` for a moment (not under
 * reduced motion). The reveal waits up to 2s until the target exists
 * and no query is fetching, a retrying query aside. At 2s the target is
 * revealed if it exists, settled or not; if it never appears the page stays at
 * the top and an error toast says so.
 */
export function useAnchorHighlight(): void {
  const { hash, key } = useLocation();
  const goneBackTo = useArrival().how === "history";
  const queryClient = useQueryClient();

  useEffect(() => {
    const id = hash.slice(1);
    if (!id || goneBackTo) {
      return;
    }
    let clearHighlight: ReturnType<typeof setTimeout> | undefined;
    let highlighted: HTMLElement | undefined;

    const reveal = (target: HTMLElement) => {
      target.scrollIntoView({ block: "start" });
      target.focus({ preventScroll: true });
      if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
        return;
      }
      target.setAttribute("data-highlighted", "");
      highlighted = target;
      clearHighlight = setTimeout(() => {
        target.removeAttribute("data-highlighted");
        highlighted = undefined;
      }, HIGHLIGHT_MS);
    };
    const stopWaiting = revealWhenSettled({ id, queryClient, reveal });

    return () => {
      stopWaiting();
      clearTimeout(clearHighlight);
      highlighted?.removeAttribute("data-highlighted");
    };
  }, [hash, key, goneBackTo, queryClient]);
}
