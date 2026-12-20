/**
 * useTheme — read/write the theme choice and observe the resolved theme.
 * Backed by the zustand theme slice. `resolvedTheme`
 * collapses `system` to the live OS preference; consumers reflect it (e.g. the
 * Settings appearance control) without re-reading matchMedia themselves.
 */
import { useUiStore } from "@/store";
import { resolveTheme, type ResolvedTheme, type Theme } from "@/store/theme";

export interface UseThemeResult {
  theme: Theme;
  setTheme: (theme: Theme) => void;
  resolvedTheme: ResolvedTheme;
}

export function useTheme(): UseThemeResult {
  const theme = useUiStore((s) => s.theme);
  const systemDark = useUiStore((s) => s.systemDark);
  const setTheme = useUiStore((s) => s.setTheme);
  return { theme, setTheme, resolvedTheme: resolveTheme(theme, systemDark) };
}
