// [kit-shadcn] Customized: trimmed to the parts cider uses (Root, Trigger,
// Content, Item, Separator) — the stock Group/Label/CheckboxItem/RadioItem/Sub
// sub-components are intentionally omitted. Content is the drawn .menu (the caller's
// width above a 210px floor that a caller's min-w-* replaces; --card on an --input
// border, 12px radius, 4px padding, no shadow) and Item the drawn .mi (36px, 12px sides, 8px radius, 14/20 at weight 500,
// 16px glyphs, disabled in --muted-foreground) with a custom `variant` prop
// ("default" | "destructive"), sidebar-accent focus and status-failed-soft destructive focus.
// A future `shadcn add dropdown-menu` would overwrite these — review before
// accepting.
import type * as React from "react";
import { DropdownMenu as DropdownMenuPrimitive } from "radix-ui";

import { cn } from "@/lib/utils";

function DropdownMenu({ ...props }: React.ComponentProps<typeof DropdownMenuPrimitive.Root>) {
  return <DropdownMenuPrimitive.Root data-slot="dropdown-menu" {...props} />;
}

function DropdownMenuTrigger({
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Trigger>) {
  return <DropdownMenuPrimitive.Trigger data-slot="dropdown-menu-trigger" {...props} />;
}

function DropdownMenuContent({
  className,
  sideOffset = 6,
  align = "end",
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Content>) {
  return (
    <DropdownMenuPrimitive.Portal>
      <DropdownMenuPrimitive.Content
        data-slot="dropdown-menu-content"
        sideOffset={sideOffset}
        align={align}
        className={cn(
          "z-50 min-w-[210px] overflow-hidden rounded-lg border border-input bg-card p-1",
          "data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95",
          className,
        )}
        {...props}
      />
    </DropdownMenuPrimitive.Portal>
  );
}

function DropdownMenuItem({
  className,
  variant = "default",
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Item> & {
  variant?: "default" | "destructive";
}) {
  return (
    <DropdownMenuPrimitive.Item
      data-slot="dropdown-menu-item"
      data-variant={variant}
      // [kit-shadcn] Customized: muted captions in a highlighted item turn --foreground,
      // since --muted-foreground measures 4.39:1 on the light --sidebar-accent fill.
      className={cn(
        "flex cursor-pointer items-center gap-2.5 rounded-md px-3 py-2 text-body font-medium outline-none select-none focus:bg-sidebar-accent focus:[&_.text-muted-foreground]:text-foreground",
        "data-[disabled]:pointer-events-none data-[disabled]:text-muted-foreground",
        "[&_svg]:pointer-events-none [&_svg]:size-4 [&_svg]:shrink-0",
        variant === "destructive"
          ? "text-status-failed focus:bg-status-failed-soft"
          : "text-foreground",
        className,
      )}
      {...props}
    />
  );
}

function DropdownMenuSeparator({
  className,
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Separator>) {
  return (
    <DropdownMenuPrimitive.Separator
      data-slot="dropdown-menu-separator"
      className={cn("mx-1.5 my-1 h-px bg-border", className)}
      {...props}
    />
  );
}

export {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
};
