import { useRef } from "react";
import type { UseMutationResult } from "@tanstack/react-query";
import { X } from "lucide-react";

import { errorMessage, type LibraryLayoutView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { cn, unreachable } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { PHONE_COLUMN, PHONE_SHEET, SheetBar, SheetLead } from "@/components/blocks/phone-sheet";
import { ErrorState } from "@/components/primitives/error-state";
import { DESKTOP_ROW_ACTION, PHONE_WIDE_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import { TidyLists } from "@/routes/admin/settings/tidy/tidy-lists";

type PlanRead = UseMutationResult<LibraryLayoutView, Error, AbortController>;

type Plan =
  | { readonly state: "reading" }
  | { readonly state: "failed"; readonly error: Error }
  | { readonly state: "read"; readonly plan: LibraryLayoutView };

const ALBUMS = { one: "album", many: "albums" } as const;
const SONGS = { one: "song", many: "songs" } as const;
const ALBUMS_CHANGE = { one: "album changes", many: "albums change" } as const;
const READING = "Reading your music folders…";
const TAKES_TIME = "This can take a few seconds.";
const NO_UNDO = "cider can't undo it.";

function planOf({ data, error }: PlanRead): Plan {
  if (error !== null) {
    return { state: "failed", error };
  }
  // With no album to change there is no list, and the dialog closes with what it showed.
  return data === undefined || data.albums === 0
    ? { state: "reading" }
    : { state: "read", plan: data };
}

function promise({ songs, albums }: LibraryLayoutView, inAlbums: boolean): string {
  const what = formatCountOf(songs, SONGS);
  const where = inAlbums ? ` in ${formatCountOf(albums, ALBUMS)}` : "";
  return `${what}${where} ${songs === 1 ? "gets" : "get"} the folder and name of a new download. No song is copied or deleted.`;
}

function lead(read: Plan): { title: string | null; phone: string; desktop: string } {
  switch (read.state) {
    case "reading":
      return { title: READING, phone: TAKES_TIME, desktop: `${READING} ${TAKES_TIME}` };
    case "failed":
      return { title: null, phone: "The switch stays off.", desktop: "The switch stays off." };
    case "read":
      return {
        title: formatCountOf(read.plan.albums, ALBUMS_CHANGE),
        phone: promise(read.plan, false),
        desktop: promise(read.plan, true),
      };
    default:
      return unreachable(read, `unknown plan: ${JSON.stringify(read)}`);
  }
}

function PlanBody({ read, onRetry }: { read: Plan; onRetry: () => void }) {
  switch (read.state) {
    case "reading":
      return (
        <>
          <Skeleton aria-hidden className="h-11 w-64 max-w-full rounded-full lg:h-9" />
          <Skeleton aria-hidden className="-mx-4 h-96 lg:mx-0 lg:rounded-lg" />
        </>
      );
    case "failed":
      return (
        <ErrorState
          title="Couldn't read your music folders"
          message={errorMessage(read.error, "cider did not answer.")}
          onRetry={onRetry}
        />
      );
    case "read":
      return <TidyLists plan={read.plan} />;
    default:
      return unreachable(read, `unknown plan: ${JSON.stringify(read)}`);
  }
}

interface TidyDialogProps {
  title: string;
  open: boolean;
  planRead: PlanRead;
  turnOn: Pick<UseMutationResult, "isPending" | "isSuccess" | "isError" | "error">;
  onClose: () => void;
  onRetry: () => void;
  onTurnOn: () => void;
}

/**
 * What a tidy-up of the music folders would do, before its switch goes on: a full screen on the
 * phone, a wide dialog from `lg`. It cannot be closed while the switch is being stored.
 */
export function TidyDialog({
  title,
  open,
  planRead,
  turnOn,
  onClose,
  onRetry,
  onTurnOn,
}: TidyDialogProps) {
  const phone = useLayout() === "phone";
  const content = useRef<HTMLDivElement>(null);
  const read = planOf(planRead);
  const words = lead(read);
  const busy = turnOn.isPending;
  // Still off as the dialog closes, so no second press starts a second scan.
  const accepted = busy || turnOn.isSuccess;
  const failure = turnOn.isError ? (
    <RowError error={turnOn.error} fallback="Couldn't turn it on." />
  ) : null;
  const accept =
    read.state === "failed" ? null : (
      <Button
        className={phone ? PHONE_WIDE_ACTION : DESKTOP_ROW_ACTION}
        disabled={read.state === "reading" || accepted}
        onClick={onTurnOn}
      >
        {accepted ? "Turning on…" : "Turn on and scan"}
      </Button>
    );
  const frame = {
    ref: content,
    scrollBody: true,
    showCloseButton: false,
    "data-visual-scope": true,
    "aria-busy": read.state === "reading" || busy,
    // The drawing opens with no control marked; focus rests on the dialog itself.
    onOpenAutoFocus: (event: Event) => {
      event.preventDefault();
      content.current?.focus();
    },
  };

  return (
    <Dialog open={open} onOpenChange={(next) => (next || busy ? undefined : onClose())}>
      {phone ? (
        <DialogContent {...frame} className={PHONE_SHEET}>
          <SheetBar
            lead={
              <SheetLead onClick={onClose} disabled={busy}>
                Cancel
              </SheetLead>
            }
            title={title}
          />
          <div className="min-h-0 flex-1 overflow-y-auto px-4 pt-4 pb-6">
            <div className={cn(PHONE_COLUMN, "flex flex-col gap-4")}>
              <div aria-live="polite" className="flex flex-col gap-1">
                {words.title === null ? null : <p className="text-section">{words.title}</p>}
                <DialogDescription className="text-body text-muted-foreground">
                  {words.phone}
                </DialogDescription>
              </div>
              <PlanBody read={read} onRetry={onRetry} />
            </div>
          </div>
          {accept === null ? null : (
            <div className="shrink-0 border-t border-border bg-card px-4 pt-2.5 pb-[max(0.75rem,var(--inset-bottom))]">
              <div className={PHONE_COLUMN}>
                <div className="mb-2 text-center text-small text-muted-foreground">
                  <p>{NO_UNDO}</p>
                  {failure}
                </div>
                {accept}
              </div>
            </div>
          )}
        </DialogContent>
      ) : (
        <DialogContent
          {...frame}
          className="top-12 left-content-center max-h-[calc(100dvh-6rem)] max-w-[min(1112px,calc(100%-var(--sidebar-width)-2rem))] translate-y-0 gap-0 p-0 sm:max-w-[min(1112px,calc(100%-var(--sidebar-width)-2rem))]"
        >
          <DialogHeader chrome={false} className="flex-row items-start gap-4 px-6 pt-5 text-left">
            <div className="min-w-0 flex-1">
              <DialogTitle className="text-section">{title}</DialogTitle>
              <DialogDescription
                aria-live="polite"
                className="mt-1 text-body text-muted-foreground"
              >
                {words.desktop}
              </DialogDescription>
            </div>
            <DialogClose asChild>
              <Button variant="ghost" size="icon" aria-label="Close" disabled={busy}>
                <X className="size-4" />
              </Button>
            </DialogClose>
          </DialogHeader>
          <DialogBody className="mx-0 my-0 flex flex-col gap-4 px-6 pt-4 pb-5">
            <PlanBody read={read} onRetry={onRetry} />
          </DialogBody>
          <DialogFooter
            chrome={false}
            className="items-center gap-2.5 border-t border-border bg-card px-6 py-3.5"
          >
            <div className="mr-auto text-small text-muted-foreground">
              {accept === null ? null : <p>{NO_UNDO}</p>}
              {failure}
            </div>
            <Button
              variant="outline"
              className={DESKTOP_ROW_ACTION}
              disabled={busy}
              onClick={onClose}
            >
              Cancel
            </Button>
            {accept}
          </DialogFooter>
        </DialogContent>
      )}
    </Dialog>
  );
}
