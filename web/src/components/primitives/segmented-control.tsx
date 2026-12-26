/**
 * SegmentedControl. A single choice among a few named options,
 * rendered as one segmented bar. Radiogroup semantics come from the shadcn
 * `RadioGroup` root (radix): arrow keys move the selection and each segment
 * carries `aria-checked`. The selected segment shows a check icon, so the
 * state never rests on colour alone; a `danger` option turns status-failed when
 * selected. The selected option's `description`, if any, renders below the bar.
 */
import { Check } from "lucide-react";
import { RadioGroup as RadioGroupPrimitive } from "radix-ui";
import { useId } from "react";

import { RadioGroup } from "@/components/ui/radio-group";
import { cn } from "@/lib/utils";

export interface SegmentedControlOption<V extends string> {
  value: V;
  label: string;
  tone?: "default" | "danger";
  description?: string;
}

export interface SegmentedControlProps<V extends string> {
  label: string;
  value: V;
  onValueChange: (v: V) => void;
  options: ReadonlyArray<SegmentedControlOption<V>>;
  disabled?: boolean;
  name?: string;
}

export function SegmentedControl<V extends string>({
  label,
  value,
  onValueChange,
  options,
  disabled,
  name,
}: SegmentedControlProps<V>) {
  const descriptionId = useId();
  const description = options.find((o) => o.value === value)?.description;

  const handleValueChange = (next: string) => {
    const option = options.find((o) => o.value === next);
    if (option) {
      onValueChange(option.value);
    }
  };

  return (
    <div className="flex flex-col gap-1.5">
      <RadioGroup
        aria-label={label}
        aria-describedby={description ? descriptionId : undefined}
        value={value}
        onValueChange={handleValueChange}
        disabled={disabled}
        name={name}
        className="flex w-full gap-0.5 rounded-md border border-input bg-secondary p-[3px] sm:inline-flex sm:w-auto"
      >
        {options.map((option) => (
          <RadioGroupPrimitive.Item
            key={option.value}
            value={option.value}
            className={cn(
              "inline-flex min-h-11 flex-1 items-center justify-center gap-1.5 rounded-[7px] px-3 text-[0.8125rem] font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50 sm:min-h-7 sm:flex-none",
              "data-[state=checked]:bg-card data-[state=unchecked]:text-secondary-foreground",
              option.tone === "danger"
                ? "data-[state=checked]:text-status-failed"
                : "data-[state=checked]:text-foreground",
            )}
          >
            <RadioGroupPrimitive.Indicator>
              <Check className="size-3.5" aria-hidden />
            </RadioGroupPrimitive.Indicator>
            {option.label}
          </RadioGroupPrimitive.Item>
        ))}
      </RadioGroup>
      {description ? (
        <p id={descriptionId} className="text-xs text-muted-foreground">
          {description}
        </p>
      ) : null}
    </div>
  );
}
