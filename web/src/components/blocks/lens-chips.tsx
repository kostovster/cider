import { RadioGroup } from "radix-ui";

import { formatCount } from "@/lib/format";
import { cn } from "@/lib/utils";

export interface LensChip<V extends string> {
  readonly value: V;
  readonly label: string;
  /** `null` while the count is not known (the list has not loaded). */
  readonly count: number | null;
}

/**
 * A list's lenses as filter chips, each with its count when known; the selected chip is filled
 * with `--foreground`. Chips are 36 px from `lg`, where they wrap, and 44 px below it,
 * where the row scrolls sideways to the screen's edge.
 */
export function LensChips<V extends string>({
  label,
  lenses,
  value,
  onChange,
  className,
}: {
  label: string;
  lenses: readonly LensChip<V>[];
  value: V;
  onChange: (value: V) => void;
  className?: string;
}) {
  const handleValueChange = (next: string) => {
    const lens = lenses.find((l) => l.value === next);
    if (lens) {
      onChange(lens.value);
    }
  };
  return (
    <RadioGroup.Root
      aria-label={label}
      value={value}
      onValueChange={handleValueChange}
      orientation="horizontal"
      className={cn(
        "-mr-[16px] flex [scrollbar-width:none] gap-2 overflow-x-auto pr-[16px] lg:mr-0 lg:flex-wrap lg:overflow-visible lg:pr-0",
        className,
      )}
    >
      {lenses.map((lens) => (
        <RadioGroup.Item
          key={lens.value}
          value={lens.value}
          className={cn(
            "group inline-flex h-11 shrink-0 items-center gap-1.5 rounded-full border border-input px-3.5 text-body font-medium whitespace-nowrap text-foreground transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring lg:h-9 lg:px-3",
            "data-[state=checked]:border-foreground data-[state=checked]:bg-foreground data-[state=checked]:text-background",
          )}
        >
          {lens.label}
          {lens.count === null ? null : (
            <>
              {" "}
              <span className="text-muted-foreground group-data-[state=checked]:text-background/70">
                {formatCount(lens.count)}
              </span>
            </>
          )}
        </RadioGroup.Item>
      ))}
    </RadioGroup.Root>
  );
}
