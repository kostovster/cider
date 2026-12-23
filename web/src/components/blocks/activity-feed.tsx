import { Link } from "react-router";
import { useInfiniteQuery } from "@tanstack/react-query";
import { CircleCheck, CircleX, type LucideIcon } from "lucide-react";

import { api, errorMessage } from "@/lib/api";
import type { DayOutcomeView, DayShow, TitleDayView } from "@/lib/api";
import { DAY_OUTCOMES, dayDetail, dayRoute, daySubject } from "@/lib/activity";
import { dayKey } from "@/lib/calendarDates";
import { formatDayMonth } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { TONE_TEXT } from "@/lib/status/chip";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { ErrorState } from "@/components/primitives/error-state";
import { Segment } from "@/components/primitives/segment";
import { Skeleton } from "@/components/ui/skeleton";

/** Which outcomes the history lists. */
export type HistoryFilter = "all" | "imported" | "failed";

const FILTERS: Readonly<Record<HistoryFilter, { label: string; show: DayShow; empty: string }>> = {
  all: { label: "All", show: undefined, empty: "Nothing imported or failed yet" },
  imported: { label: "Imported", show: "imported", empty: "Nothing imported yet" },
  failed: { label: "Failed", show: "failed", empty: "Nothing failed" },
};

const FILTER_ORDER: readonly HistoryFilter[] = ["all", "imported", "failed"];

const PAGE_SIZE = 25;
const FIRST_PAGE: string | undefined = undefined;
const SKELETON_ROWS = 4;

const ICONS: Readonly<Record<DayOutcomeView, LucideIcon>> = {
  imported: CircleCheck,
  upgraded: CircleCheck,
  looking: CircleX,
  got_nothing: CircleX,
  arrived_later: CircleCheck,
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

function dayName(day: string): string {
  // Without a time zone the text reads as that day's local midnight.
  return day === dayKey(new Date()) ? "Today" : formatDayMonth(`${day}T00:00:00`);
}

function HistoryRow({ day, layout }: { day: TitleDayView; layout: Layout }) {
  const outcome = DAY_OUTCOMES[day.outcome];
  const Icon = ICONS[day.outcome];
  const detail = dayDetail(day);
  return (
    <li className="grid grid-cols-[16px_minmax(0,1fr)_auto] items-start gap-3 border-t border-border px-4 py-3 first:border-t-0 @max-[20rem]:grid-cols-[16px_minmax(0,1fr)] @max-[20rem]:gap-y-0">
      <Icon aria-hidden className={cn("mt-0.5 size-[16px]", TONE_TEXT[outcome.tone])} />
      <div className="min-w-0">
        <p className={layout === "desktop" ? "text-body" : "text-body-m"}>
          <span className={cn("font-medium", TONE_TEXT[outcome.tone])}>{outcome.word}</span>
          {" · "}
          <Link
            to={dayRoute(day)}
            className="font-medium break-words hover:underline focus-visible:underline focus-visible:outline-none"
          >
            {daySubject(day)}
          </Link>
        </p>
        {detail ? <p className="text-small break-words text-muted-foreground">{detail}</p> : null}
      </div>
      <time
        dateTime={day.day}
        className="text-small whitespace-nowrap text-muted-foreground @max-[20rem]:col-start-2"
      >
        {dayName(day.day)}
      </time>
    </li>
  );
}

const FOOT_LINK =
  "flex min-h-11 w-full items-center border-t border-border px-4 text-left font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset disabled:opacity-50";

function useTitleDays(show: DayShow) {
  return useInfiniteQuery({
    queryKey: queryKeys.activity(show),
    initialPageParam: FIRST_PAGE,
    queryFn: ({ pageParam, signal }) =>
      api.listTitleDays({ cursor: pageParam, limit: PAGE_SIZE, show }, signal),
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

/**
 * What arrived and what failed, a row per title and day, the newest first and one page at a
 * time, with Older paging back.
 */
export function ActivityHistory({ filter, layout }: { filter: HistoryFilter; layout: Layout }) {
  const { show, empty } = FILTERS[filter];
  const query = useTitleDays(show);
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
  const days = query.data.pages.flatMap((page) => page.items);
  if (days.length === 0) {
    return <EmptyHistory text={text}>{empty}</EmptyHistory>;
  }
  return (
    <div className={cn(CARD_SURFACE, "@container")}>
      <ul aria-label="History">
        {days.map((day) => (
          <HistoryRow key={day.key} day={day} layout={layout} />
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
