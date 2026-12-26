import type * as React from "react";
import { RadioGroup as RadioGroupPrimitive } from "radix-ui";

// [kit-shadcn] Customized: the CLI resolved the `cn` util to the unrelated npm package
// "cn" (and added it to package.json); rewritten to the project helper, no new dependency.
import { cn } from "@/lib/utils";

// [kit-shadcn] Customized: the item draws the palette A radio (R3-06): a 20 px ring on the
// --input line that a 6 px --link ring fills when checked, in place of the stock dot. Its
// children render beside the ring inside the item, so a whole row can be one radio and one
// tap target.

function RadioGroup({
  className,
  ...props
}: React.ComponentProps<typeof RadioGroupPrimitive.Root>) {
  return (
    <RadioGroupPrimitive.Root
      data-slot="radio-group"
      className={cn("grid gap-3", className)}
      {...props}
    />
  );
}

function RadioGroupItem({
  className,
  children,
  ...props
}: React.ComponentProps<typeof RadioGroupPrimitive.Item>) {
  return (
    <RadioGroupPrimitive.Item
      data-slot="radio-group-item"
      className={cn(
        "group/radio inline-flex shrink-0 items-center gap-3 rounded-full text-left outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50",
        className,
      )}
      {...props}
    >
      <span
        aria-hidden
        data-slot="radio-group-indicator"
        className="size-5 shrink-0 rounded-full border-[1.5px] border-input transition-[border-width,border-color] group-data-[state=checked]/radio:border-[6px] group-data-[state=checked]/radio:border-link"
      />
      {children}
    </RadioGroupPrimitive.Item>
  );
}

export { RadioGroup, RadioGroupItem };
