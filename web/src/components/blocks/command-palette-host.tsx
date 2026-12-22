/**
 * Lazy boundary for the ⌘K palette: the `cmdk`
 * dep + the palette body live in a separate chunk, loaded once the page is idle
 * or when the palette opens, whichever comes first.
 *
 * Once loaded, `CommandPalette` stays mounted (its inner Dialog owns the
 * open/close + exit transition); unmounting on close would cut the close
 * animation and re-pay the chunk cost on every re-open.
 */
import { Suspense, lazy, useEffect, useState } from "react";

import { reloadIfRestarted } from "@/lib/restart";
import { useUiStore } from "@/store";

const NO_IDLE_CALLBACK_MS = 2000;

const loadPalette = () => import("@/components/blocks/command-palette");

const CommandPalette = lazy(async () => {
  try {
    const { CommandPalette } = await loadPalette();
    return { default: CommandPalette };
  } catch (error) {
    // A page opened before an update names a file cider no longer holds.
    if (await reloadIfRestarted()) {
      // Stay suspended until the reload replaces the page.
      return new Promise<never>(() => {});
    }
    throw error;
  }
});

function onceIdle(run: () => void): () => void {
  // Safari has no idle callback.
  if (typeof window.requestIdleCallback !== "function") {
    const timer = setTimeout(run, NO_IDLE_CALLBACK_MS);
    return () => clearTimeout(timer);
  }
  const handle = window.requestIdleCallback(run);
  return () => window.cancelIdleCallback(handle);
}

export function CommandPaletteHost() {
  const open = useUiStore((s) => s.commandPaletteOpen);
  const [mounted, setMounted] = useState(false);

  useEffect(() => {
    if (open) {
      setMounted(true);
    }
  }, [open]);

  useEffect(
    () =>
      onceIdle(() => {
        // A load that fails while nobody asked for the palette waits for its opening.
        loadPalette().then(
          () => setMounted(true),
          () => undefined,
        );
      }),
    [],
  );

  if (!mounted) {
    return null;
  }

  return (
    <Suspense fallback={null}>
      <CommandPalette />
    </Suspense>
  );
}
