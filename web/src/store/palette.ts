/**
 * Command-palette open state. Transient — not persisted (see
 * store/index.ts partialize).
 */
import type { StateCreator } from "zustand";

export interface CommandPaletteSlice {
  commandPaletteOpen: boolean;
  setCommandPaletteOpen: (open: boolean) => void;
  toggleCommandPalette: () => void;
}

export const createCommandPaletteSlice: StateCreator<
  CommandPaletteSlice,
  [],
  [],
  CommandPaletteSlice
> = (set) => ({
  commandPaletteOpen: false,
  setCommandPaletteOpen: (open) => set({ commandPaletteOpen: open }),
  toggleCommandPalette: () => set((state) => ({ commandPaletteOpen: !state.commandPaletteOpen })),
});
