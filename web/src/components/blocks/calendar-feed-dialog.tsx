import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { Calendar, Check, ChevronRight, CircleCheck, Copy, Plus } from "lucide-react";

import { api, errorMessage, type CalendarTokenView, type CreatedCalendarToken } from "@/lib/api";
import { copyToClipboard } from "@/lib/clipboard";
import { formatCountOf, formatUnixDayMonth, isToday } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { TONE_TEXT } from "@/lib/status";
import { cn } from "@/lib/utils";
import { revealLockProps } from "@/components/blocks/reveal-once-dialog";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "@/components/ui/sheet";

const INTRO =
  "Subscribe in Apple Calendar, Google Calendar or Outlook. The feed carries the last 7 days and the next 4 weeks, episodes, movies and albums.";

function feedUrl(token: string): string {
  const url = new URL("/api/calendar.ics", window.location.origin);
  url.searchParams.set("token", token);
  return url.toString();
}

function day(unixSecs: number, now: Date): string {
  return isToday(unixSecs, now.getTime()) ? "today" : formatUnixDayMonth(unixSecs, now.getTime());
}

function linkLine(link: CalendarTokenView, now: Date): string {
  const read = link.last_used_at ? `last read ${day(link.last_used_at, now)}` : "never read yet";
  const expiry = link.expires_at ? `expires ${day(link.expires_at, now)}` : "never expires";
  return `Made ${day(link.created_at, now)} · ${read} · ${expiry}`;
}

function linkName(link: { readonly name?: string | null }): string {
  return link.name || "Feed link";
}

function useCalendarFeed() {
  const queryClient = useQueryClient();
  const [made, setMade] = useState<CreatedCalendarToken | null>(null);
  const links = useQuery({
    queryKey: queryKeys.calendarTokens(),
    queryFn: ({ signal }) => api.listCalendarTokens(signal),
    select: (all: CalendarTokenView[]) =>
      all.filter((link) => !link.revoked).sort((a, b) => b.created_at - a.created_at),
  });
  const refresh = () => queryClient.invalidateQueries({ queryKey: queryKeys.calendarTokens() });
  const make = useMutation({
    mutationFn: () => api.createCalendarToken({}),
    onSuccess: (created) => {
      setMade(created);
      return refresh();
    },
  });
  const revoke = useMutation({
    mutationFn: (id: number) => api.revokeCalendarToken(id),
    onSuccess: () => {
      toast.success("Feed link revoked");
      return refresh();
    },
  });
  return { links, made, setMade, make, revoke };
}

type Feed = ReturnType<typeof useCalendarFeed>;

type Size = "sm" | "m";

function LinkRow({ link, feed, size }: { link: CalendarTokenView; feed: Feed; size: Size }) {
  const { revoke } = feed;
  const failed = revoke.isError && revoke.variables === link.id;
  return (
    <li className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-3 px-4 py-3">
      <div className="min-w-0">
        <p className="text-body font-medium">{linkName(link)}</p>
        <p className="text-small text-muted-foreground">{linkLine(link, new Date())}</p>
        {failed ? (
          <p role="alert" className={cn("text-small", TONE_TEXT.failed)}>
            {errorMessage(revoke.error, "Could not revoke the link.")}
          </p>
        ) : null}
      </div>
      <Button
        variant="outline"
        className={cn(
          "text-destructive",
          size === "sm" ? "h-8 px-3 text-small" : "h-11 px-4 text-body-m",
        )}
        disabled={revoke.isPending && revoke.variables === link.id}
        onClick={() => revoke.mutate(link.id)}
      >
        Revoke
      </Button>
    </li>
  );
}

function LinkList({ feed, size }: { feed: Feed; size: Size }) {
  const { links } = feed;
  if (links.error) {
    return (
      <p role="alert" className={cn("px-4 py-3 text-small", TONE_TEXT.failed)}>
        {errorMessage(links.error, "Could not load the feed links.")}
      </p>
    );
  }
  return (
    <ul className="divide-y divide-border">
      {(links.data ?? []).map((link) => (
        <LinkRow key={link.id} link={link} feed={feed} size={size} />
      ))}
    </ul>
  );
}

function MakeError({ feed }: { feed: Feed }) {
  return feed.make.isError ? (
    <p role="alert" className={cn("text-small", TONE_TEXT.failed)}>
      {errorMessage(feed.make.error, "Could not make a feed link.")}
    </p>
  ) : null;
}

function MadeNotice({ made, size }: { made: CreatedCalendarToken; size: Size }) {
  return (
    <div className="flex gap-3 rounded-lg border border-border px-4 py-3">
      <CircleCheck className={cn("size-5 shrink-0", TONE_TEXT.available)} aria-hidden />
      <div>
        <p className={cn("font-medium", size === "sm" ? "text-body" : "text-body-m")}>
          {made.name ? `Feed link made for ${made.name}` : "Feed link made"}
        </p>
        <p className="text-small text-muted-foreground">
          Copy it now. cider keeps only a fingerprint of it, so this is the one time it is shown.
        </p>
      </div>
    </div>
  );
}

function CopyButton({ url, size, onFail }: { url: string; size: Size; onFail: () => void }) {
  const [copied, setCopied] = useState(false);
  const handleCopy = async () => {
    if (await copyToClipboard(url)) {
      setCopied(true);
    } else {
      onFail();
    }
  };
  const Icon = copied ? Check : Copy;
  return (
    // copy never rejects; a failed copy shows the manual-copy line.
    <Button
      onClick={() => void handleCopy()}
      className={
        size === "sm"
          ? "h-8 shrink-0 px-3 text-body has-[>svg]:px-3"
          : "h-11 w-full px-4 text-body-m has-[>svg]:px-4"
      }
    >
      <Icon className={size === "sm" ? "size-4" : "size-5"} aria-hidden />
      {copied ? "Copied" : size === "sm" ? "Copy" : "Copy link"}
    </Button>
  );
}

// Rendered keyed on the token, so each new link starts uncopied and comes into view.
function MadeLink({ made, size }: { made: CreatedCalendarToken; size: Size }) {
  const [manual, setManual] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    ref.current?.scrollIntoView({ block: "start" });
  }, []);
  const url = feedUrl(made.token);
  const copy = <CopyButton url={url} size={size} onFail={() => setManual(true)} />;
  const wide = size === "m";
  return (
    <div ref={ref} className="flex flex-col gap-4">
      <MadeNotice made={made} size={size} />
      <div className="flex flex-col gap-2">
        <div className="flex min-h-11 items-center gap-2 rounded-lg border border-input bg-background py-2 pr-2 pl-3">
          <output
            aria-label="Feed link"
            className="min-w-0 flex-1 font-mono text-small wrap-anywhere select-all"
          >
            {url}
          </output>
          {wide ? null : copy}
        </div>
        {wide ? copy : null}
        {manual ? (
          <p role="alert" className={cn("text-small", TONE_TEXT.failed)}>
            The link could not be copied: select it and copy it.
          </p>
        ) : null}
        <p className="text-small text-muted-foreground">
          Paste it as a subscribed calendar. Anyone with the link can read what is coming, nothing
          else.
        </p>
      </div>
    </div>
  );
}

function FeedLinks({ feed, size }: { feed: Feed; size: Size }) {
  return (
    <div>
      <h3 className="mb-2 text-body-m leading-5 font-semibold">Feed links</h3>
      <div className="overflow-hidden rounded-lg border border-border">
        <LinkList feed={feed} size={size} />
      </div>
    </div>
  );
}

const SM_BUTTON = "h-9 px-3.5 text-body has-[>svg]:px-3.5";

function MakeButton({
  feed,
  size,
  wide,
  label,
}: {
  feed: Feed;
  size: Size;
  wide: boolean;
  label: string;
}) {
  return (
    <Button
      variant="outline"
      className={cn(
        size === "sm" ? SM_BUTTON : "h-11 px-4 text-body-m has-[>svg]:px-4",
        wide && "w-full",
      )}
      disabled={feed.make.isPending}
      onClick={() => feed.make.mutate()}
    >
      <Plus className={size === "sm" ? "size-4" : "size-5"} aria-hidden />
      {label}
    </Button>
  );
}

// While a new link shows only Done closes the dialog, so the link is not lost to a stray click.
function FeedDialog({ feed, open, onClose }: { feed: Feed; open: boolean; onClose: () => void }) {
  const { made } = feed;
  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : onClose())}>
      <DialogContent
        scrollBody
        data-visual-scope
        {...(made ? revealLockProps : {})}
        className="top-30 max-h-[calc(100dvh-10rem)] translate-y-0 gap-0 p-0 sm:max-w-140"
      >
        <DialogHeader chrome={false} className="px-6 pt-5 pb-3 text-left">
          <DialogTitle className="text-subsection">Calendar feed</DialogTitle>
          <DialogDescription className={made ? "sr-only" : "text-small text-muted-foreground"}>
            {INTRO}
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="m-0 flex flex-col gap-6 px-6 pb-4">
          {made ? <MadeLink key={made.token} made={made} size="sm" /> : null}
          <FeedLinks feed={feed} size="sm" />
          <MakeError feed={feed} />
        </DialogBody>
        <DialogFooter className="m-0 rounded-b-lg px-6">
          <MakeButton
            feed={feed}
            size="sm"
            wide={false}
            label={made ? "Another link" : "New feed link"}
          />
          <Button variant="secondary" className={SM_BUTTON} onClick={onClose}>
            Done
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** The desktop Calendar feed button, opening the feed dialog: every link with Revoke, and New feed link. */
export function CalendarFeedButton() {
  const feed = useCalendarFeed();
  const [open, setOpen] = useState(false);
  const handleClose = () => {
    setOpen(false);
    feed.setMade(null);
  };
  return (
    <>
      <Button variant="outline" className={SM_BUTTON} onClick={() => setOpen(true)}>
        <Calendar className="size-4" aria-hidden />
        Calendar feed
      </Button>
      <FeedDialog feed={feed} open={open} onClose={handleClose} />
    </>
  );
}

function rowSummary(links: readonly CalendarTokenView[] | undefined, now: Date): string {
  if (links === undefined) {
    return "";
  }
  if (links.length === 0) {
    return "No feed links yet";
  }
  const lastRead = Math.max(...links.map((link) => link.last_used_at ?? 0));
  const read = lastRead > 0 ? `last read ${day(lastRead, now)}` : "never read yet";
  return `${formatCountOf(links.length, { one: "link", many: "links" })} · ${read}`;
}

function SheetBody({ feed, children }: { feed: Feed; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-6 overflow-y-auto">
      {feed.made ? (
        <MadeLink key={feed.made.token} made={feed.made} size="m" />
      ) : (
        <p className="text-small text-muted-foreground">{INTRO}</p>
      )}
      <div className="flex flex-col gap-4">
        <FeedLinks feed={feed} size="m" />
        {children}
      </div>
    </div>
  );
}

/** The phone Calendar feed row: the links' count and last read; it opens the feed sheet. */
export function CalendarFeedRow() {
  const feed = useCalendarFeed();
  const [open, setOpen] = useState(false);
  const titleId = useId();
  const lineId = useId();
  const handleClose = () => {
    setOpen(false);
    feed.setMade(null);
  };
  return (
    <>
      <button
        type="button"
        aria-labelledby={titleId}
        aria-describedby={lineId}
        onClick={() => setOpen(true)}
        className="grid min-h-16 w-full grid-cols-[32px_minmax(0,1fr)_auto] items-center gap-3 rounded-lg border border-border bg-card py-2.5 pr-2 pl-4 text-left shadow-card focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
      >
        <span className="grid size-8 place-items-center rounded-lg bg-secondary" aria-hidden>
          <Calendar className="size-4.5" />
        </span>
        <span className="min-w-0">
          <span id={titleId} className="block text-body-m font-medium">
            Calendar feed
          </span>
          <span id={lineId} className="block text-small text-muted-foreground">
            {rowSummary(feed.links.data, new Date())}
          </span>
        </span>
        <span className="flex w-11 justify-center text-muted-foreground" aria-hidden>
          <ChevronRight className="size-5" />
        </span>
      </button>
      <Sheet open={open} onOpenChange={(next) => (next ? setOpen(true) : handleClose())}>
        <SheetContent
          side="bottom"
          data-visual-scope
          {...(feed.made ? revealLockProps : { showCloseButton: false })}
          className="top-14 gap-0 rounded-t-2xl border-border bg-card pb-[calc(16px+var(--inset-bottom))]"
        >
          <div className="flex min-h-0 flex-1 flex-col px-4">
            <div aria-hidden className="mx-auto mt-2 h-1 w-9 rounded-full bg-muted-foreground/40" />
            <div className="flex h-14 items-center justify-between">
              <SheetTitle className="text-subsection">Calendar feed</SheetTitle>
              <SheetDescription className="sr-only">{INTRO}</SheetDescription>
              <Button variant="link" className="-mr-2 h-11 px-2 text-body-m" onClick={handleClose}>
                Done
              </Button>
            </div>
            <SheetBody feed={feed}>
              <div className="flex flex-col gap-2">
                <MakeButton
                  feed={feed}
                  size="m"
                  wide
                  label={feed.made ? "Another link" : "New feed link"}
                />
                <MakeError feed={feed} />
              </div>
            </SheetBody>
          </div>
        </SheetContent>
      </Sheet>
    </>
  );
}
