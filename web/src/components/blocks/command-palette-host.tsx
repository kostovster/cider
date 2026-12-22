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

import { reloadIfRestarted } from "@/lib/restart";
import { useUiStore } from "@/store";

const CommandPalette = lazy(async () => {
  try {
    const { CommandPalette } = await import("@/components/blocks/command-palette");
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
