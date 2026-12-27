import type { ReactNode } from "react";
import { ChevronLeft } from "lucide-react";

import { DialogTitle } from "@/components/ui/dialog";

/** The phone's full-screen sheet, as the classes of a `DialogContent` with `scrollBody`. */
export const PHONE_SHEET =
  "top-0 left-0 h-dvh max-h-none w-full max-w-none translate-x-0 translate-y-0 gap-0 rounded-none border-0 bg-background p-0 pr-(--inset-right) pl-(--inset-left) shadow-none sm:max-w-none";

/** The column of a phone sheet's content, bounded on a wide phone. */
export const PHONE_COLUMN = "mx-auto w-full max-w-3xl";

/**
 * A phone sheet's bar: `lead` at its left end, the dialog's title in the middle, or in the room
 * `lead` leaves where enlarged text needs it.
 */
export function SheetBar({ lead, title }: { lead: ReactNode; title: string }) {
  return (
    <div className="@container mt-1 shrink-0">
      <div className="grid min-h-13 grid-cols-[88px_minmax(0,1fr)_88px] items-center border-b border-border px-1 @max-[20rem]:grid-cols-[max-content_minmax(0,1fr)]">
        <div className="flex">{lead}</div>
        <DialogTitle className="text-center text-body-m font-semibold @max-[13rem]:px-0">
          {title}
        </DialogTitle>
      </div>
    </div>
  );
}

/** The word at the left end of a phone sheet's bar, with a chevron when it leads `back`. */
export function SheetLead({
  onClick,
  back,
  disabled,
  children,
}: {
  onClick: () => void;
  back?: boolean;
  disabled?: boolean;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      className="flex h-11 items-center gap-1 rounded-md px-3 text-body-m font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50"
    >
      {back ? <ChevronLeft className="size-5" aria-hidden /> : null}
      {children}
    </button>
  );
}
