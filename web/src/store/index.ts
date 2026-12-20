/**
 * The one client store (`useUiStore`). Durable prefs persist under the
 * `cider.ui` localStorage key; transient slices reset on reload.
 */
import { create } from "zustand";
import { persist } from "zustand/middleware";

import { createThemeSlice, type ThemeSlice } from "./theme";
import { createCommandPaletteSlice, type CommandPaletteSlice } from "./palette";
import { createAddTitleModalSlice, type AddTitleModalSlice } from "./add-title";

export type UiState = ThemeSlice & CommandPaletteSlice & AddTitleModalSlice;

/**
 * Build a persisted store instance. The app uses the `useUiStore` singleton
 * below; tests call this directly to model a page reload (a fresh instance that
 * reads `cider.ui` from storage and merges it over the slice defaults), so the
 * persist config is never duplicated.
 */
export function createUiStore() {
  return create<UiState>()(
    persist(
      (...a) => ({
        ...createThemeSlice(...a),
        ...createCommandPaletteSlice(...a),
        ...createAddTitleModalSlice(...a),
      }),
      {
        name: "cider.ui",
        partialize: (state) => ({ theme: state.theme }),
      },
    ),
  );
}

export const useUiStore = createUiStore();
