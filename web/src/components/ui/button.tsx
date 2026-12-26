import type * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";
import { Slot } from "radix-ui";

import { cn } from "@/lib/utils";

// [kit-shadcn] Customized to the Cider DS buttons tile: font weight 500 as the
// drawn .btn (destructive 600), destructive as a
// status-failed soft tint with colored text (recessive, not solid red), ghost
// in --foreground at rest as the drawn .btn.ghost, outline and ghost on the --accent
// fill while the menu they open is open (the drawn open trigger), outline a transparent button on the --input line with no
// shadow, secondary on the --secondary surface, link in --link, and DS-aligned
// metrics: 13px base label (in rem, so it grows with the text size), 17px default
// glyph, icon-lg at 38px. The additive xs/icon/icon-* sizes and link are app-only.
const buttonVariants = cva(
  "inline-flex shrink-0 items-center justify-center gap-2 rounded-md text-[0.8125rem] whitespace-nowrap transition-all outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:pointer-events-none disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-[17px]",
  {
    variants: {
      variant: {
        default: "bg-primary font-medium text-primary-foreground hover:bg-primary/90",
        destructive:
          "bg-status-failed-soft font-semibold text-status-failed hover:bg-status-failed/25 focus-visible:ring-status-failed/20",
        outline:
          "border border-input bg-transparent font-medium hover:bg-accent hover:text-accent-foreground aria-[haspopup=menu]:aria-expanded:bg-accent",
        secondary: "bg-secondary font-medium text-secondary-foreground hover:bg-secondary/80",
        ghost:
          "font-medium text-foreground hover:bg-accent hover:text-accent-foreground aria-[haspopup=menu]:aria-expanded:bg-accent dark:hover:bg-accent/50",
        link: "font-medium text-link underline-offset-4 hover:underline",
      },
      size: {
        default: "px-[18px] py-[9px] has-[>svg]:px-4",
        xs: "h-6 gap-1 rounded-md px-2 text-xs has-[>svg]:px-1.5 [&_svg:not([class*='size-'])]:size-3",
        sm: "gap-1.5 rounded-sm px-3 py-1.5 text-xs has-[>svg]:px-2.5",
        lg: "rounded-md px-6 py-3 text-[0.9375rem] has-[>svg]:px-4",
        icon: "size-9",
        "icon-xs": "size-6 rounded-md [&_svg:not([class*='size-'])]:size-3",
        "icon-sm": "size-8",
        "icon-lg": "size-[38px]",
      },
    },
    defaultVariants: {
      variant: "default",
      size: "default",
    },
  },
);

function Button({
  className,
  variant = "default",
  size = "default",
  asChild = false,
  ...props
}: React.ComponentProps<"button"> &
  VariantProps<typeof buttonVariants> & {
    asChild?: boolean;
  }) {
  const Comp = asChild ? Slot.Root : "button";

  return (
    <Comp
      data-slot="button"
      data-variant={variant}
      data-size={size}
      className={cn(buttonVariants({ variant, size, className }))}
      {...props}
    />
  );
}

export { Button, buttonVariants };
