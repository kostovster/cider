import type * as React from "react";
import { XIcon } from "lucide-react";
import { Dialog as DialogPrimitive } from "radix-ui";

import { returningFocus } from "@/lib/usedControls";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";

function Dialog({ ...props }: React.ComponentProps<typeof DialogPrimitive.Root>) {
  return <DialogPrimitive.Root data-slot="dialog" {...props} />;
}

function DialogTrigger({ ...props }: React.ComponentProps<typeof DialogPrimitive.Trigger>) {
  return <DialogPrimitive.Trigger data-slot="dialog-trigger" {...props} />;
}

function DialogPortal({ ...props }: React.ComponentProps<typeof DialogPrimitive.Portal>) {
  return <DialogPrimitive.Portal data-slot="dialog-portal" {...props} />;
}

function DialogClose({ ...props }: React.ComponentProps<typeof DialogPrimitive.Close>) {
  return <DialogPrimitive.Close data-slot="dialog-close" {...props} />;
}

function DialogOverlay({
  className,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Overlay>) {
  return (
    <DialogPrimitive.Overlay
      data-slot="dialog-overlay"
      // [kit-shadcn] Customized: the scrim is the --overlay token (the foreground
      // dims a white page in light; the background dims in dark), not bg-black/50.
      className={cn(
        "fixed inset-0 z-50 bg-overlay data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0",
        className,
      )}
      {...props}
    />
  );
}

function DialogContent({
  className,
  children,
  showCloseButton = true,
  scrollBody = false,
  onCloseAutoFocus,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Content> & {
  showCloseButton?: boolean;
  scrollBody?: boolean;
}) {
  return (
    <DialogPortal data-slot="dialog-portal">
      <DialogOverlay />
      <DialogPrimitive.Content
        data-slot="dialog-content"
        className={cn(
          // [kit-shadcn] cd-pop easing: the animate-in/out
          // utilities activate via tw-animate-css; ease is tuned to the DS pop.
          // [kit-shadcn] Customized: the surface is --card with the card shadow
          // (transparent in dark), as the palette A dialog draws it.
          // [kit-shadcn] Customized: added `wrap-anywhere [&>*]:min-w-0` so one
          // unbroken token (a release or file name) cannot push a grid child —
          // whose default min-width is auto — past the surface's own max-width.
          // [kit-shadcn] Customized: the 16 px beside the surface stay px, so enlarged
          // text takes no width from it.
          "fixed top-[50%] left-[50%] z-50 grid w-full max-w-[calc(100%-32px)] translate-x-[-50%] translate-y-[-50%] gap-4 rounded-lg border bg-card p-6 wrap-anywhere shadow-card duration-200 ease-[cubic-bezier(0.16,1,0.3,1)] outline-none data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 sm:max-w-lg [&>*]:min-w-0",
          // [kit-shadcn] Customized: opt-in `scrollBody` caps the surface to the
          // viewport and hands scrolling to `DialogBody`, so the header, footer
          // and close button stay in view. Without it the surface is unchanged.
          // A direct `<form>` child wrapping the body and footer becomes a
          // shrinkable flex column too; a block form keeps `min-height: auto`,
          // so its body would never scroll and the footer would be clipped.
          scrollBody &&
            "flex max-h-[90dvh] flex-col overflow-hidden [&>form]:flex [&>form]:min-h-0 [&>form]:flex-col",
          className,
        )}
        // [kit-shadcn] Customized: the stock dialog returns the focus to a DialogTrigger
        // alone; one opened by its `open` left it on the body.
        onCloseAutoFocus={returningFocus(onCloseAutoFocus)}
        {...props}
      >
        {children}
        {showCloseButton && (
          // [kit-shadcn] Customized: below `lg` the padding (and its negative margin, so
          // the icon keeps its place) makes the close a 44 px tap target.
          <DialogPrimitive.Close
            data-slot="dialog-close"
            className="absolute top-4 right-4 rounded-xs opacity-70 ring-offset-background transition-opacity hover:opacity-100 focus:ring-2 focus:ring-ring focus:ring-offset-2 focus:outline-hidden disabled:pointer-events-none data-[state=open]:bg-accent data-[state=open]:text-muted-foreground max-lg:-m-3.5 max-lg:p-3.5 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4"
          >
            <XIcon />
            <span className="sr-only">Close</span>
          </DialogPrimitive.Close>
        )}
      </DialogPrimitive.Content>
    </DialogPortal>
  );
}

function DialogHeader({
  className,
  chrome = true,
  ...props
}: React.ComponentProps<"div"> & { chrome?: boolean }) {
  return (
    <div
      data-slot="dialog-header"
      className={cn(
        "flex flex-col gap-2 text-center sm:text-left",
        // [kit-shadcn] Modal chrome: a bordered header band flush to the
        // DialogContent p-6 edges via the negative-margin trick. `chrome={false}`
        // opts out for command palettes and sr-only headers, which keep the
        // plain shadcn header.
        // [kit-shadcn] Customized: a container, so its title can clear the close button.
        chrome && "@container -m-6 mb-0 rounded-t-lg border-b border-border px-6 py-4",
        className,
      )}
      {...props}
    />
  );
}

function DialogFooter({
  className,
  chrome = true,
  showCloseButton = false,
  children,
  ...props
}: React.ComponentProps<"div"> & {
  chrome?: boolean;
  showCloseButton?: boolean;
}) {
  return (
    <div
      data-slot="dialog-footer"
      className={cn(
        "flex flex-col-reverse gap-2 sm:flex-row sm:justify-end",
        // [kit-shadcn] DS modal chrome: a bordered bg-card footer
        // band flush to the DialogContent p-6 edges. `chrome={false}` opts out.
        chrome && "-m-6 mt-0 rounded-b-lg border-t border-border bg-card px-6 py-4",
        className,
      )}
      {...props}
    >
      {children}
      {showCloseButton && (
        <DialogPrimitive.Close asChild>
          <Button variant="outline">Close</Button>
        </DialogPrimitive.Close>
      )}
    </div>
  );
}

// [kit-shadcn] Added: the scrolling region of a `scrollBody` DialogContent.
// It bleeds to the surface's p-6 edges and keeps a 4px inset so the focus
// ring of a field at its edge is not clipped by the scroller.
function DialogBody({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="dialog-body"
      className={cn("-mx-6 -my-1 min-h-0 flex-1 overflow-y-auto px-6 py-1", className)}
      {...props}
    />
  );
}

function DialogTitle({ className, ...props }: React.ComponentProps<typeof DialogPrimitive.Title>) {
  return (
    <DialogPrimitive.Title
      data-slot="dialog-title"
      // [kit-shadcn] Customized: with enlarged text on a phone the title stays off the close button.
      className={cn("text-lg leading-none font-semibold @max-[13rem]:px-4", className)}
      {...props}
    />
  );
}

function DialogDescription({
  className,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Description>) {
  return (
    <DialogPrimitive.Description
      data-slot="dialog-description"
      className={cn("text-sm text-muted-foreground", className)}
      {...props}
    />
  );
}

export {
  Dialog,
  DialogBody,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogOverlay,
  DialogPortal,
  DialogTitle,
  DialogTrigger,
};
