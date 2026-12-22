import { useId, useState } from "react";
import { Link } from "react-router";
import type { UseQueryResult } from "@tanstack/react-query";
import { ChevronRight, CircleAlert } from "lucide-react";

import { errorMessage, type HomeView, type QueueItemView } from "@/lib/api";
import { libraryLines, needsYou, type AttentionItem, type LibraryLine } from "@/lib/attention";
import { formatBytes, formatCount, formatCountOf } from "@/lib/format";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { AttentionList } from "@/components/blocks/attention-list";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { ErrorState } from "@/components/primitives/error-state";
import { Button } from "@/components/ui/button";
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "@/components/ui/sheet";
import { Skeleton } from "@/components/ui/skeleton";
import { useQueueContext } from "@/routes/admin/queueSocket";
import { settingsHref } from "@/routes/admin/settings/sections";

const FOCUS_RING =
  "focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset";

const CHEVRON = <ChevronRight className="size-4.5 text-muted-foreground" aria-hidden />;

function NeedsYouPanel({ items }: { items: readonly AttentionItem[] }) {
  const titleId = useId();
  return (
    <section aria-labelledby={titleId} className={CARD_SURFACE}>
      <div className="flex h-12 items-center border-b border-border px-4">
        <h2 id={titleId} className="text-body font-semibold">
          Needs you{" "}
          <span className="ml-0.5 font-medium text-muted-foreground">
            {formatCount(items.length)}
          </span>
        </h2>
      </div>
      <AttentionList items={items} />
    </section>
  );
}

function needLine(items: readonly AttentionItem[]): string {
  return `${formatCount(items.length)} ${items.length === 1 ? "needs" : "need"} you`;
}

function NeedsYouRow({ items }: { items: readonly AttentionItem[] }) {
  const [open, setOpen] = useState(false);
  const titleId = useId();
  const lineId = useId();
  const title = needLine(items);
  return (
    <>
      <button
        type="button"
        aria-labelledby={titleId}
        aria-describedby={lineId}
        onClick={() => setOpen(true)}
        className={cn(
          CARD_SURFACE,
          "grid min-h-16 w-full grid-cols-[32px_minmax(0,1fr)_auto] items-center gap-3 py-2.5 pr-2 pl-4 text-left",
          FOCUS_RING,
        )}
      >
        <span className="grid size-[32px] place-items-center rounded-lg bg-secondary" aria-hidden>
          <CircleAlert className="size-[18px]" />
        </span>
        <span className="min-w-0">
          <span id={titleId} className="block text-body-m font-medium">
            {title}
          </span>
          <span id={lineId} className="block text-body text-muted-foreground">
            {items.map((item) => item.summary).join(" · ")}
          </span>
        </span>
        <span className="flex w-11 justify-center text-muted-foreground" aria-hidden>
          <ChevronRight className="size-5" />
        </span>
      </button>
      <Sheet open={open} onOpenChange={setOpen}>
        <SheetContent
          side="bottom"
          showCloseButton={false}
          className="gap-0 rounded-t-2xl border-border bg-card pb-[calc(16px+var(--inset-bottom))]"
        >
          <div className="flex min-h-0 flex-1 flex-col">
            <div aria-hidden className="mx-auto mt-2 h-1 w-9 rounded-full bg-muted-foreground/40" />
            <div className="flex h-14 items-center justify-between px-4">
              <SheetTitle className="text-subsection">Needs you</SheetTitle>
              <SheetDescription className="sr-only">{title}</SheetDescription>
              <Button
                variant="link"
                className="-mr-2 h-11 px-2 text-body-m"
                onClick={() => setOpen(false)}
              >
                Done
              </Button>
            </div>
            <div className="overflow-y-auto border-t border-border">
              <AttentionList items={items} onOpen={() => setOpen(false)} />
            </div>
          </div>
        </SheetContent>
      </Sheet>
    </>
  );
}

const IN_FLIGHT = [
  ["downloading", "downloading"],
  ["queued", "queued"],
  ["paused", "paused"],
] as const satisfies readonly (readonly [QueueItemView["state"]["kind"], string])[];

function DownloadingRow({ layout }: { layout: Layout }) {
  const { items } = useQueueContext();
  if (items === null) {
    return (
      <div className="flex min-h-12 items-center px-4">
        <Skeleton className="h-4 w-36" />
      </div>
    );
  }
  const parts = IN_FLIGHT.map(([kind, word]) => ({
    count: items.filter((item) => item.state.kind === kind).length,
    word,
  })).filter(({ count }) => count > 0);
  const [lead, ...rest] = parts.map(({ count, word }) => `${formatCount(count)} ${word}`);
  return (
    <Link
      to="/admin/downloads#downloading"
      className={cn(
        "grid min-h-12 grid-cols-[minmax(0,1fr)_auto] items-center gap-3 px-4 py-2",
        layout === "phone" && "min-h-11",
        FOCUS_RING,
      )}
    >
      <span className="text-body">
        <span className="font-medium">{lead ?? "Nothing downloading"}</span>
        {rest.length > 0 ? (
          <span className="text-muted-foreground">{` · ${rest.join(" · ")}`}</span>
        ) : null}
      </span>
      {CHEVRON}
    </Link>
  );
}

function Stat({ to, value, label }: { to: string; value: string; label: string }) {
  return (
    <Link
      to={to}
      className={cn(
        "min-h-19 px-4 py-3.5 odd:border-r odd:border-border nth-[n+3]:border-t nth-[n+3]:border-border",
        FOCUS_RING,
      )}
    >
      <span className="block text-section tabular-nums">{value}</span>{" "}
      <span className="block text-small text-muted-foreground">{label}</span>
    </Link>
  );
}

function Stats({ library }: { library: HomeView["library"] }) {
  return (
    <div className="grid grid-cols-2 border-t border-border">
      <Stat to="/admin/movies" value={formatCount(library.movies)} label="Movies" />
      <Stat to="/admin/series" value={formatCount(library.series)} label="Series" />
      <Stat
        to="/admin/artists"
        value={formatCount(library.albums)}
        label={`Albums · ${formatCountOf(library.artists, { one: "artist", many: "artists" })}`}
      />
      <Stat
        to={settingsHref("library", "root-folders")}
        value={formatBytes(library.free_bytes)}
        label="Free space"
      />
    </div>
  );
}

function Line({ line }: { line: LibraryLine }) {
  return (
    <Link
      to={line.to}
      className={cn(
        "grid min-h-12 grid-cols-[minmax(0,1fr)_auto] items-center gap-3 px-4 py-2",
        FOCUS_RING,
      )}
    >
      <span className="text-body">
        <span className="font-medium">{line.lead}</span>
        {line.rest === null ? null : (
          <span className="text-muted-foreground">{` · ${line.rest}`}</span>
        )}
        <span className="block text-small text-muted-foreground">{line.detail}</span>
      </span>
      {CHEVRON}
    </Link>
  );
}

/** The Library panel: what downloads now, four numbers and the backlog links; without `home`, the first alone. */
export function LibraryPanel({ home, layout }: { home: HomeView | null; layout: Layout }) {
  const titleId = useId();
  const lines = home ? libraryLines(home) : [];
  const card = (
    <div className={CARD_SURFACE}>
      {layout === "desktop" ? (
        <div className="flex h-12 items-center border-b border-border px-4">
          <h2 id={titleId} className="text-body font-semibold">
            Library
          </h2>
        </div>
      ) : null}
      <DownloadingRow layout={layout} />
      {home ? <Stats library={home.library} /> : null}
      {lines.length > 0 ? (
        <div className="divide-y divide-border border-t border-border">
          {lines.map((line) => (
            <Line key={line.kind} line={line} />
          ))}
        </div>
      ) : null}
    </div>
  );
  return (
    <section aria-labelledby={titleId} className="flex flex-col gap-2">
      {layout === "phone" ? (
        <h2 id={titleId} className="mt-2 text-small font-semibold text-muted-foreground">
          Library
        </h2>
      ) : null}
      {card}
    </section>
  );
}

function SideSkeleton() {
  return (
    <div aria-hidden className={cn(CARD_SURFACE, "flex flex-col gap-3 p-4")}>
      <Skeleton className="h-4 w-24" />
      <Skeleton className="h-10 w-full" />
      <Skeleton className="h-10 w-full" />
    </div>
  );
}

/** Needs you for Home's read: its rows, nothing when nothing needs the operator, or the read's error with Retry. */
export function NeedsYou({ home, layout }: { home: UseQueryResult<HomeView>; layout: Layout }) {
  if (home.isPending) {
    return <SideSkeleton />;
  }
  if (home.isError) {
    return (
      <ErrorState
        title="Couldn't load what needs you"
        message={errorMessage(home.error, "Could not load what needs you.")}
        onRetry={() => void home.refetch()}
      />
    );
  }
  const items = needsYou(home.data);
  if (items.length === 0) {
    return null;
  }
  return layout === "desktop" ? <NeedsYouPanel items={items} /> : <NeedsYouRow items={items} />;
}
