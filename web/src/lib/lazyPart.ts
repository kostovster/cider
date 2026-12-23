/** Parts of the app in files of their own, fetched when they are drawn or ahead of that. */
import { useEffect, useState, type ComponentType } from "react";

import { reloadIfRestarted } from "@/lib/restart";

const NO_IDLE_CALLBACK_MS = 2000;

/** A part of the app whose code comes in a file of its own. */
export interface LazyPart<P> {
  /** The part once its file is there, else `null`. */
  readonly loaded: () => ComponentType<P> | null;
  /** Fetches the file for a part to draw now; a file an update replaced loads the page anew. */
  readonly open: () => Promise<ComponentType<P>>;
  /** Fetches the file before it is asked for, and says whether it came; it never rejects. */
  readonly loadAhead: () => Promise<boolean>;
}

export function lazyPart<P>(load: () => Promise<ComponentType<P>>): LazyPart<P> {
  let part: ComponentType<P> | null = null;
  const fetchPart = async () => (part ??= await load());
  return {
    loaded: () => part,
    open: async () => {
      try {
        return await fetchPart();
      } catch (error) {
        // A page opened before an update names a file cider no longer holds.
        if (await reloadIfRestarted()) {
          // Stay unsettled until the reload replaces the page.
          return new Promise<never>(() => {});
        }
        throw error;
      }
    },
    loadAhead: async () => {
      try {
        await fetchPart();
        return true;
      } catch {
        // Nobody asked for the part yet: its opening fetches it again and handles a failure.
        return false;
      }
    },
  };
}

/**
 * The part to draw, or `null` while its file is on its way or the part is not `wanted`. Throws
 * in render when the file cannot be had. A part already there is drawn at once.
 */
export function useLazyPart<P>(part: LazyPart<P>, wanted = true): ComponentType<P> | null {
  const [shown, setShown] = useState(part.loaded);
  const [failure, setFailure] = useState<{ readonly error: unknown } | null>(null);

  // State and not `Suspense`, which keeps a placeholder up for at least 300 ms.
  useEffect(() => {
    if (!wanted || shown !== null) {
      return;
    }
    const show = async () => {
      try {
        const opened = await part.open();
        setShown(() => opened);
      } catch (error) {
        setFailure({ error });
      }
    };
    void show();
  }, [part, wanted, shown]);

  if (failure !== null) {
    throw failure.error;
  }
  return wanted ? shown : null;
}

/** Runs `run` once the page is idle; the returned function calls it off. */
export function onceIdle(run: () => void): () => void {
  // Safari has no idle callback.
  if (typeof window.requestIdleCallback !== "function") {
    const timer = setTimeout(run, NO_IDLE_CALLBACK_MS);
    return () => clearTimeout(timer);
  }
  const handle = window.requestIdleCallback(run);
  return () => window.cancelIdleCallback(handle);
}
