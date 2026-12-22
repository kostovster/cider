import { Suspense, lazy, useEffect, useState } from "react";

import { reloadIfRestarted } from "@/lib/restart";
import { useUiStore } from "@/store";

const NO_IDLE_CALLBACK_MS = 2000;

const loadPalette = () => import("@/components/blocks/command-palette/palette");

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

  useEffect(() => {
    const loadAhead = async () => {
      try {
        await loadPalette();
      } catch {
        // Nobody asked for the palette yet: its opening loads it again and handles a failure.
        return;
      }
      setMounted(true);
    };
    // loadAhead catches its own failure.
    return onceIdle(() => void loadAhead());
  }, []);

  // Mounted once and for good: an unmount on close would cut the dialog's exit short.
  if (!mounted) {
    return null;
  }

  return (
    <Suspense fallback={null}>
      <CommandPalette />
    </Suspense>
  );
}
