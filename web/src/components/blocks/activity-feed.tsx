import { Link } from "react-router";
import { useInfiniteQuery } from "@tanstack/react-query";
import { CircleCheck, CircleMinus, CircleX, Download, type LucideIcon } from "lucide-react";

import { api, errorMessage } from "@/lib/api";
import type { ActivityEntryView, ActivityKindView } from "@/lib/api";
import { ACTIVITY_OUTCOMES, activityDetail, activityRoute, activitySubject } from "@/lib/activity";
import { isSameDay } from "@/lib/calendarDates";
import { formatDayMonth } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { TONE_TEXT } from "@/lib/status";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { ErrorState } from "@/components/primitives/error-state";
import { Segment } from "@/components/primitives/segment";
import { Skeleton } from "@/components/ui/skeleton";

/** Which outcomes the history lists. */
export type HistoryFilter = "all" | "imported" | "failed";

const FILTERS: Readonly<
  Record<HistoryFilter, { label: string; kinds: readonly ActivityKindView[]; empty: string }>
> = {
  all: {
    label: "All",
    kinds: ["imported", "upgraded", "failed"],
    empty: "Nothing imported or failed yet",
  },
  imported: { label: "Imported", kinds: ["imported", "upgraded"], empty: "Nothing imported yet" },
  failed: { label: "Failed", kinds: ["failed"], empty: "Nothing failed" },
};

const FILTER_ORDER: readonly HistoryFilter[] = ["all", "imported", "failed"];

const PAGE_SIZE = 25;
const FIRST_PAGE: string | undefined = undefined;
const SKELETON_ROWS = 4;

const ICONS: Readonly<Record<ActivityKindView, LucideIcon>> = {
  grabbed: Download,
  imported: CircleCheck,
  upgraded: CircleCheck,
  failed: CircleX,
  deleted: CircleMinus,
  auto_unmonitored: CircleMinus,
};

/** The All / Imported / Failed segment over the history. */
export function HistorySegment({
  value,
  onChange,
}: {
  value: HistoryFilter;
  onChange: (value: HistoryFilter) => void;
}) {
  return (
    <Segment
      label="Show"
      options={FILTER_ORDER.map((filter) => ({ value: filter, label: FILTERS[filter].label }))}
      value={value}
      onChange={onChange}
    />
  );
}

function dayOf(at: string): string {
  return isSameDay(new Date(at), new Date()) ? "Today" : formatDayMonth(at);
}

function HistoryRow({ entry, layout }: { entry: ActivityEntryView; layout: Layout }) {
  const outcome = ACTIVITY_OUTCOMES[entry.kind];
  const Icon = ICONS[entry.kind];
  const subject = activitySubject(entry);
  const detail = activityDetail(entry);
  const to = activityRoute(entry);
  return (
    <li className="grid grid-cols-[16px_1fr_auto] items-start gap-3 border-t border-border px-4 py-3 first:border-t-0">
      <Icon aria-hidden className={cn("mt-0.5 size-4", TONE_TEXT[outcome.tone])} />
      <div className="min-w-0">
        <p className={layout === "desktop" ? "text-body" : "text-body-m"}>
          <span className={cn("font-medium", TONE_TEXT[outcome.tone])}>{outcome.word}</span>
          {" · "}
          {to ? (
            <Link
              to={to}
              className="font-medium break-words hover:underline focus-visible:underline focus-visible:outline-none"
            >
              {subject}
            </Link>
          ) : (
            <span className="font-medium break-words">{subject}</span>
          )}
        </p>
        {detail ? <p className="text-small break-words text-muted-foreground">{detail}</p> : null}
      </div>
      <time dateTime={entry.at} className="text-small whitespace-nowrap text-muted-foreground">
        {dayOf(entry.at)}
      </time>
    </li>
  );
}

const FOOT_LINK =
  "flex min-h-11 w-full items-center border-t border-border px-4 text-left font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset disabled:opacity-50";

function useActivityPages(kinds: readonly ActivityKindView[]) {
  return useInfiniteQuery({
    queryKey: queryKeys.activity(kinds),
    initialPageParam: FIRST_PAGE,
    queryFn: ({ pageParam, signal }) =>
      api.listActivity({ cursor: pageParam, limit: PAGE_SIZE, kinds }, signal),
    getNextPageParam: (lastPage) => lastPage.nextCursor ?? undefined,
  });
}

function HistorySkeleton() {
  return (
    <div className="flex flex-col gap-4 rounded-lg border border-border bg-card p-4 shadow-card">
      {Array.from({ length: SKELETON_ROWS }, (_, i) => (
        <Skeleton key={i} className="h-10 w-full" />
      ))}
    </div>
  );
}

function EmptyHistory({ text, children }: { text: string; children: string }) {
  return (
    <p
      className={cn(
        "rounded-lg border border-border bg-card px-4 py-3 text-muted-foreground shadow-card",
        text,
      )}
    >
      {children}
    </p>
  );
}

function OlderFooter({
  failed,
  error,
  hasNext,
  fetching,
  text,
  onOlder,
}: {
  failed: boolean;
  error: unknown;
  hasNext: boolean;
  fetching: boolean;
  text: string;
  onOlder: () => void;
}) {
  return (
    <>
      {failed ? (
        <p role="alert" className="border-t border-border px-4 py-3 text-small text-status-failed">
          Couldn't load older entries: {errorMessage(error, "the request failed.")}
        </p>
      ) : null}
      {hasNext ? (
        <button type="button" className={cn(FOOT_LINK, text)} disabled={fetching} onClick={onOlder}>
          Older
        </button>
      ) : null}
    </>
  );
}

/** The newest imports and failures, one page at a time, with Older paging back. */
export function ActivityHistory({ filter, layout }: { filter: HistoryFilter; layout: Layout }) {
  const { kinds, empty } = FILTERS[filter];
  const query = useActivityPages(kinds);
  const text = layout === "desktop" ? "text-body" : "text-body-m";

  if (query.isPending) {
    return <HistorySkeleton />;
  }
  if (query.isError && query.data === undefined) {
    return (
      <ErrorState
        title="Couldn't load the history"
        message={errorMessage(query.error, "Failed to load the history.")}
        // refetch never rejects; a failure renders this error state again.
        onRetry={() => void query.refetch()}
      />
    );
  }
  const entries = query.data.pages.flatMap((page) => page.items);
  if (entries.length === 0) {
    return <EmptyHistory text={text}>{empty}</EmptyHistory>;
  }
  return (
    <div className={CARD_SURFACE}>
      <ul aria-label="History">
        {entries.map((entry) => (
          <HistoryRow key={entry.key} entry={entry} layout={layout} />
        ))}
      </ul>
      <OlderFooter
        failed={query.isFetchNextPageError}
        error={query.error}
        hasNext={query.hasNextPage}
        fetching={query.isFetchingNextPage}
        text={text}
        // fetchNextPage never rejects; a failure lands in isFetchNextPageError.
        onOlder={() => void query.fetchNextPage()}
      />
    </div>
  );
}
