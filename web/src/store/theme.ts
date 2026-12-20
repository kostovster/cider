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

function prefersDark(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches
  );
}

function isTheme(s: string): s is Theme {
  // `.includes` is invariant in its arg type; the readonly-string cast is the
  // sanctioned workaround so a plain string can be tested against the union.
  return (VALID as readonly string[]).includes(s);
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
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    const mql = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = (e: MediaQueryListEvent): void => {
      set({ systemDark: e.matches });
      if (get().theme === "system") {
        applyTheme(e.matches ? "dark" : "light");
      }
    };
    // addEventListener is the modern API; older Safari only has addListener.
    if (typeof mql.addEventListener === "function") {
      mql.addEventListener("change", onChange);
    } else if (typeof mql.addListener === "function") {
      mql.addListener(onChange);
    }
  }

  return {
    theme: readStoredTheme(),
    systemDark: prefersDark(),
    setTheme: (theme) => {
      mirrorTheme(theme);
      set({ theme });
      applyTheme(resolveTheme(theme, get().systemDark));
    },
  };
};
