import { useEffect, useState } from "react";

import { lazyPart, onceIdle, useLazyPart } from "@/lib/lazyPart";
import { useUiStore } from "@/store";

const palettePart = lazyPart(
  async () => (await import("@/components/blocks/command-palette/palette")).CommandPalette,
);

export function CommandPaletteHost() {
  const open = useUiStore((s) => s.commandPaletteOpen);
  // Mounted once and for good: an unmount on close would cut the dialog's exit short.
  const [mounted, setMounted] = useState(false);
  const CommandPalette = useLazyPart(palettePart, mounted);

  useEffect(() => {
    if (open) {
      setMounted(true);
    }
  }, [open]);

  useEffect(() => {
    const loadAhead = async () => {
      if (await palettePart.loadAhead()) {
        setMounted(true);
      }
    };
    return onceIdle(() => void loadAhead());
  }, []);

  return CommandPalette === null ? null : <CommandPalette />;
}
