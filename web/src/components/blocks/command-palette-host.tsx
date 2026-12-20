/**
 * Lazy boundary for the ⌘K palette: the `cmdk`
 * dep + the palette body live in a separate chunk and load only the first time
 * the palette opens.
 *
 * Once the palette has opened, `CommandPalette` stays mounted (its inner Dialog
 * owns the open/close + exit transition); unmounting on close would cut the
 * close animation and re-pay the chunk cost on every re-open.
 */
import { Suspense, lazy, useEffect, useState } from "react";

import { useUiStore } from "@/store";

// A tab opened before a deploy names chunk files the server no longer holds, so
// a failed chunk load reloads the page; the stamp keeps a chunk that still fails
// after that reload from reloading again and again, and the error screen shows.
const RELOADED_AT_KEY = "cider.chunk-reload-at";
const RELOAD_WINDOW_MS = 10_000;

function reloadOnce(): boolean {
  const now = Date.now();
  if (now - Number(sessionStorage.getItem(RELOADED_AT_KEY)) < RELOAD_WINDOW_MS) {
    return false;
  }
  sessionStorage.setItem(RELOADED_AT_KEY, String(now));
  window.location.reload();
  return true;
}

const CommandPalette = lazy(() =>
  import("@/components/blocks/command-palette").then(
    (m) => ({ default: m.CommandPalette }),
    (error: unknown) => {
      if (reloadOnce()) {
        // Stay suspended until the reload replaces the page.
        return new Promise<never>(() => {});
      }
      throw error;
    },
  ),
);

export function CommandPaletteHost() {
  const open = useUiStore((s) => s.commandPaletteOpen);
  const [everOpened, setEverOpened] = useState(false);

  useEffect(() => {
    if (open) {
      setEverOpened(true);
    }
  }, [open]);

  if (!everOpened) {
    return null;
  }

  return (
    <Suspense fallback={null}>
      <CommandPalette />
    </Suspense>
  );
}
