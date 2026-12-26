import type * as React from "react";
import { XIcon } from "lucide-react";
import { Dialog as SheetPrimitive } from "radix-ui";

import { returningFocus } from "@/lib/usedControls";
import { cn } from "@/lib/utils";

function Sheet({ ...props }: React.ComponentProps<typeof SheetPrimitive.Root>) {
  return <SheetPrimitive.Root data-slot="sheet" {...props} />;
}

function SheetTrigger({ ...props }: React.ComponentProps<typeof SheetPrimitive.Trigger>) {
  return <SheetPrimitive.Trigger data-slot="sheet-trigger" {...props} />;
}

function SheetClose({ ...props }: React.ComponentProps<typeof SheetPrimitive.Close>) {
  return <SheetPrimitive.Close data-slot="sheet-close" {...props} />;
}

function SheetPortal({ ...props }: React.ComponentProps<typeof SheetPrimitive.Portal>) {
  return <SheetPrimitive.Portal data-slot="sheet-portal" {...props} />;
}

function SheetOverlay({
  className,
  ...props
}: React.ComponentProps<typeof SheetPrimitive.Overlay>) {
  return (
    <SheetPrimitive.Overlay
      data-slot="sheet-overlay"
      // [kit-shadcn] Customized: the scrim is the --overlay token, as the dialog's,
      // with an opacity 0.2s ease fade, not the stock bg-black/50.
      className={cn(
        "fixed inset-0 z-50 bg-overlay duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0",
        className,
      )}
      {...props}
    />
  );
}

type SheetSide = "top" | "right" | "bottom" | "left";

// [kit-shadcn] Customized: the panel pads by the device's side insets on the edges
// it touches, and its close button clears the right one: `viewport-fit=cover`
// lays the page under a landscape phone's notch. Applied after `className`, so a
// caller's `p-0` keeps the insets.
const SAFE_AREA: Record<SheetSide, { panel: string; close: string }> = {
  right: { panel: "pr-(--inset-right)", close: "right-[calc(1rem+var(--inset-right))]" },
  left: { panel: "pl-(--inset-left)", close: "right-4" },
  top: {
    panel: "pr-(--inset-right) pl-(--inset-left)",
    close: "right-[calc(1rem+var(--inset-right))]",
  },
  bottom: {
    panel: "pr-(--inset-right) pl-(--inset-left)",
    close: "right-[calc(1rem+var(--inset-right))]",
  },
};

function SheetContent({
  className,
  children,
  side = "right",
  showCloseButton = true,
  onCloseAutoFocus,
  ...props
}: React.ComponentProps<typeof SheetPrimitive.Content> & {
  side?: SheetSide;
  showCloseButton?: boolean;
}) {
  return (
    <SheetPortal>
      <SheetOverlay />
      <SheetPrimitive.Content
        data-slot="sheet-content"
        // [kit-shadcn] Customized: panel slide timing matches the design bundle's
        // mobile drawer — transform 0.22s ease both ways,
        // replacing the stock 300/500ms enter/exit durations.
        // [kit-shadcn] Customized: added `wrap-anywhere` so one unbroken token (a
        // release or file name) wraps inside the panel instead of painting past
        // it — this is the mobile modal, so it carries the same exposure
        // DialogContent did. The Dialog's `[&>*]:min-w-0` half has no analogue
        // here: automatic min-width applies on the main axis, which for this
        // column flex container is vertical.
        className={cn(
          "fixed z-50 flex flex-col gap-4 bg-background wrap-anywhere shadow-lg transition ease-in-out data-[state=closed]:animate-out data-[state=closed]:duration-[220ms] data-[state=open]:animate-in data-[state=open]:duration-[220ms]",
          side === "right" &&
            "inset-y-0 right-0 h-full w-3/4 border-l data-[state=closed]:slide-out-to-right data-[state=open]:slide-in-from-right sm:max-w-sm",
          side === "left" &&
            "inset-y-0 left-0 h-full w-3/4 border-r data-[state=closed]:slide-out-to-left data-[state=open]:slide-in-from-left sm:max-w-sm",
          side === "top" &&
            "inset-x-0 top-0 h-auto border-b data-[state=closed]:slide-out-to-top data-[state=open]:slide-in-from-top",
          side === "bottom" &&
            "inset-x-0 bottom-0 h-auto border-t data-[state=closed]:slide-out-to-bottom data-[state=open]:slide-in-from-bottom",
          className,
          SAFE_AREA[side].panel,
        )}
        // [kit-shadcn] Customized: the focus goes back to what opened it, as the dialog's.
        onCloseAutoFocus={returningFocus(onCloseAutoFocus)}
        {...props}
      >
        {children}
        {showCloseButton && (
          <SheetPrimitive.Close
            className={cn(
              "absolute top-4 rounded-xs opacity-70 ring-offset-background transition-opacity hover:opacity-100 focus:ring-2 focus:ring-ring focus:ring-offset-2 focus:outline-hidden disabled:pointer-events-none data-[state=open]:bg-secondary",
              SAFE_AREA[side].close,
            )}
          >
            <XIcon className="size-4" />
            <span className="sr-only">Close</span>
          </SheetPrimitive.Close>
        )}
      </SheetPrimitive.Content>
    </SheetPortal>
  );
}

function SheetHeader({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="sheet-header"
      className={cn("flex flex-col gap-1.5 p-4", className)}
      {...props}
    />
  );
}

function SheetFooter({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="sheet-footer"
      className={cn("mt-auto flex flex-col gap-2 p-4", className)}
      {...props}
    />
  );
}

function SheetTitle({ className, ...props }: React.ComponentProps<typeof SheetPrimitive.Title>) {
  return (
    <SheetPrimitive.Title
      data-slot="sheet-title"
      className={cn("font-semibold text-foreground", className)}
      {...props}
    />
  );
}

function SheetDescription({
  className,
  ...props
}: React.ComponentProps<typeof SheetPrimitive.Description>) {
  return (
    <SheetPrimitive.Description
      data-slot="sheet-description"
      className={cn("text-sm text-muted-foreground", className)}
      {...props}
    />
  );
}

export {
  Sheet,
  SheetTrigger,
  SheetClose,
  SheetContent,
  SheetHeader,
  SheetFooter,
  SheetTitle,
  SheetDescription,
};
