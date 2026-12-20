import { Segment } from "@/components/primitives/segment";
import { useTheme } from "@/components/primitives/use-theme";
import { useLayout } from "@/hooks/useLayout";
import { cn } from "@/lib/utils";
import type { Theme } from "@/store/theme";

const THEME_OPTIONS = [
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
  { value: "system", label: "System" },
] as const satisfies ReadonlyArray<{ value: Theme; label: string }>;

/**
 * The theme for this browser, saved as soon as it changes: a Theme row from `lg`,
 * the bar alone below it. `inCard` draws it as a row of the card around it.
 */
export function AppearanceCard({ inCard = false }: { inCard?: boolean }) {
  const { theme, setTheme } = useTheme();
  const layout = useLayout();
  if (layout === "phone") {
    const bar = (
      <Segment label="Theme" options={THEME_OPTIONS} value={theme} onChange={setTheme} fill />
    );
    return inCard ? <div className="px-4 py-3">{bar}</div> : bar;
  }
  return (
    <div
      className={cn(
        "flex min-h-14 items-center justify-between gap-6 px-4",
        inCard ? "py-2.5" : "rounded-lg border border-border bg-card py-3",
      )}
    >
      <span className="text-body">Theme</span>
      <Segment label="Theme" options={THEME_OPTIONS} value={theme} onChange={setTheme} />
    </div>
  );
}
