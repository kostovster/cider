/**
 * Holds the operator's explicit choice (`light` | `dark` | `system`) and
 * derives the resolved theme. `system` reads the OS preference live via a
 * matchMedia listener wired once at module load, so an OS flip updates the
 * resolved theme without a reload. The boot script in index.html applies
 * the class before paint; this slice keeps it in sync afterwards.
 */
import type { StateCreator } from "zustand";

export type Theme = "light" | "dark" | "system";
export type ResolvedTheme = "light" | "dark";

const THEME_KEY = "cider.theme";
const VALID: readonly Theme[] = ["light", "dark", "system"];

function isTheme(s: string): s is Theme {
  return VALID.some((theme) => theme === s);
}

function readStoredTheme(): Theme {
  try {
    const raw = localStorage.getItem(THEME_KEY);
    if (raw !== null && isTheme(raw)) {
      return raw;
    }
  } catch {
    /* localStorage unavailable */
  }
  return "system";
}

// Mirror the theme choice to `cider.theme` for the synchronous boot script.
function mirrorTheme(theme: Theme): void {
  try {
    localStorage.setItem(THEME_KEY, theme);
  } catch {
    /* localStorage unavailable */
  }
}

export function resolveTheme(theme: Theme, systemDark: boolean): ResolvedTheme {
  if (theme === "system") {
    return systemDark ? "dark" : "light";
  }
  return theme;
}

/** Apply the resolved theme to <html> by toggling the `.dark` class. */
export function applyTheme(resolved: ResolvedTheme): void {
  if (typeof document === "undefined") {
    return;
  }
  document.documentElement.classList.toggle("dark", resolved === "dark");
}

export interface ThemeSlice {
  theme: Theme;
  /** Tracks the OS preference; updated by the matchMedia listener. */
  systemDark: boolean;
  setTheme: (theme: Theme) => void;
}

export const createThemeSlice: StateCreator<ThemeSlice, [], [], ThemeSlice> = (set, get) => {
  const prefersDark = window.matchMedia("(prefers-color-scheme: dark)");
  prefersDark.addEventListener("change", (e) => {
    set({ systemDark: e.matches });
    if (get().theme === "system") {
      applyTheme(e.matches ? "dark" : "light");
    }
  });

  return {
    theme: readStoredTheme(),
    systemDark: prefersDark.matches,
    setTheme: (theme) => {
      mirrorTheme(theme);
      set({ theme });
      applyTheme(resolveTheme(theme, get().systemDark));
    },
  };
};
