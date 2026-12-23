import { RadioGroup } from "radix-ui";

import { cn } from "@/lib/utils";

interface SegmentOption<V extends string> {
  readonly value: V;
  readonly label: string;
  /** Marks a destructive choice, which reads as one while selected. */
  readonly danger?: boolean;
}

/**
 * One choice among a few as a segmented bar. `fill` stretches the bar across its row,
 * each segment an equal share.
 */
export function Segment<V extends string>({
  label,
  options,
  value,
  onChange,
  fill = false,
}: {
  label: string;
  options: readonly SegmentOption<V>[];
  value: V;
  onChange: (value: V) => void;
  fill?: boolean;
}) {
  const handleValueChange = (next: string) => {
    const option = options.find((o) => o.value === next);
    if (option) {
      onChange(option.value);
    }
  };
  return (
    <RadioGroup.Root
      aria-label={label}
      value={value}
      onValueChange={handleValueChange}
      className={cn(
        "max-w-full shrink-0 flex-wrap gap-0.5 rounded-[10px] bg-secondary p-0.75",
        fill ? "flex w-full" : "inline-flex",
      )}
    >
      {options.map((option) => (
        <RadioGroup.Item
          key={option.value}
          value={option.value}
          className={cn(
            fill && "flex-1 justify-center",
            "inline-flex h-11 items-center rounded-[7px] px-[14px] text-body font-medium whitespace-nowrap transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring lg:h-7.5 lg:px-[12px]",
            "data-[state=unchecked]:text-muted-on-fill",
            option.danger
              ? "data-[state=checked]:bg-background data-[state=checked]:text-status-failed data-[state=checked]:shadow-[inset_0_0_0_1px_var(--status-failed-dot)]"
              : "data-[state=checked]:bg-foreground data-[state=checked]:text-background",
          )}
        >
          {option.label}
        </RadioGroup.Item>
      ))}
    </RadioGroup.Root>
  );
}
