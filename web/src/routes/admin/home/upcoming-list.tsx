import { useState } from "react";
import type { UseQueryResult } from "@tanstack/react-query";

import type { CalendarItemView } from "@/lib/api";
import { addDays, dayKey, isSameDay } from "@/lib/calendarDates";
import { FIND_RELEASES, FindReleasesIcon } from "@/lib/findReleases";
import { formatCountOf, formatDayHeading } from "@/lib/format";
import { downloadProgressByAlbum, downloadProgressByMovie } from "@/lib/queueProgress";
import { episodeReleasesSubject, movieReleasesSubject } from "@/lib/releaseHeading";
import {
  keeps,
  rowKey,
  rowTitle,
  splitAtDay,
  stillMissing,
  upcomingDays,
  type UpcomingDay,
  type UpcomingLens,
  type UpcomingRow,
} from "@/lib/upcoming";
import { cn, unreachable } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { useMinuteTick } from "@/hooks/useMinuteTick";
import { useOpenParts } from "@/hooks/useOpenParts";
import { QueryBand } from "@/components/blocks/query-band";
import { ReleasePickerDialog, type ReleaseTarget } from "@/components/blocks/release-picker";
import { UpcomingDesktopRow, UpcomingPhoneRow } from "@/components/blocks/upcoming-row";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { PHONE_ICON_BUTTON } from "@/components/primitives/phone-search";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import type { Windows } from "@/routes/admin/home/upcoming-reads";
import { useQueueContext } from "@/routes/admin/queueSocket";

const PHONE_FIRST_DAYS = 7;
// The list's parts that open on request, as the address names them.
const PARTS = { rest: "rest", after: "after" } as const;

interface Pick {
  readonly rowTitle: string;
  readonly target: ReleaseTarget;
  readonly subject: string;
  readonly profileId: number;
}

function pickOf(row: UpcomingRow): Pick | null {
  switch (row.kind) {
    case "episode": {
      const { series, episode, season_number } = row.item;
      return episode.state === "missing"
        ? {
            rowTitle: rowTitle(row),
            target: { kind: "episode", seriesId: series.id, episodeId: episode.id },
            subject: episodeReleasesSubject({ series, seasonNumber: season_number, episode }),
            profileId: series.quality_profile_id,
          }
        : null;
    }
    case "movie": {
      const { movie } = row.item;
      return movie.state === "missing" && movie.only_in_cinemas_since === null
        ? {
            rowTitle: rowTitle(row),
            target: { kind: "movie", id: movie.id },
            subject: movieReleasesSubject(movie),
            profileId: movie.quality_profile_id,
          }
        : null;
    }
    case "drop":
    case "album":
      return null;
    default:
      return unreachable(row, `unknown row: ${String(row)}`);
  }
}

function PickButton({
  pick,
  layout,
  onPick,
}: {
  pick: Pick;
  layout: Layout;
  onPick: (pick: Pick) => void;
}) {
  return layout === "desktop" ? (
    <Button
      variant="outline"
      className="h-8 px-3 text-small has-[>svg]:px-3"
      onClick={() => onPick(pick)}
    >
      <FindReleasesIcon className="size-4" aria-hidden />
      {FIND_RELEASES}
    </Button>
  ) : (
    <button
      type="button"
      aria-label={`${FIND_RELEASES}: ${pick.rowTitle}`}
      onClick={() => onPick(pick)}
      className={cn(PHONE_ICON_BUTTON, "size-[44px]")}
    >
      <FindReleasesIcon className="size-[20px]" aria-hidden />
    </button>
  );
}

function DayHeading({ day, now, layout }: { day: Date; now: Date; layout: Layout }) {
  const today = isSameDay(day, now);
  if (layout === "phone") {
    return (
      <h3 className="mt-5 mb-2 flex items-baseline gap-2 text-small font-semibold text-muted-foreground">
        {today ? <span className="text-foreground">Today</span> : null}
        {formatDayHeading(day, now)}
      </h3>
    );
  }
  return (
    <h3 className="flex h-11 items-baseline gap-2 px-4 pt-3 text-small font-semibold">
      {today ? "Today" : formatDayHeading(day, now)}
      {today ? (
        <span className="font-medium text-muted-foreground">{formatDayHeading(day, now)}</span>
      ) : null}
    </h3>
  );
}

function useRowProgress(): (row: UpcomingRow) => number | null {
  const items = useQueueContext();
  const movies = downloadProgressByMovie(items ?? []);
  const albums = downloadProgressByAlbum(items ?? []);
  return (row) => {
    switch (row.kind) {
      case "movie":
        return movies.get(row.item.movie.id) ?? null;
      case "album":
        return albums.get(row.item.id) ?? null;
      case "episode":
      case "drop":
        return null;
      default:
        return unreachable(row, `unknown row: ${String(row)}`);
    }
  };
}

function Days({
  days,
  now,
  layout,
  onPick,
}: {
  days: readonly UpcomingDay[];
  now: Date;
  layout: Layout;
  onPick: (pick: Pick) => void;
}) {
  useMinuteTick();
  const progressOf = useRowProgress();
  return (
    <ol className={cn(layout === "desktop" && "divide-y divide-border")}>
      {days.map(({ day, rows }) => (
        <li key={dayKey(day)}>
          <DayHeading day={day} now={now} layout={layout} />
          <ul className={cn(layout === "phone" && [CARD_SURFACE, "divide-y divide-border"])}>
            {rows.map((row) => {
              const pick = pickOf(row);
              const action = pick ? (
                <PickButton pick={pick} layout={layout} onPick={onPick} />
              ) : undefined;
              const Row = layout === "desktop" ? UpcomingDesktopRow : UpcomingPhoneRow;
              return <Row key={rowKey(row)} row={row} progress={progressOf(row)} action={action} />;
            })}
          </ul>
        </li>
      ))}
    </ol>
  );
}

function ListSkeleton() {
  return (
    <div aria-hidden className="flex flex-col gap-3 p-4">
      {[0, 1, 2].map((i) => (
        <Skeleton key={i} className="h-12 w-full" />
      ))}
    </div>
  );
}

function ShowMore({
  layout,
  label,
  onClick,
}: {
  layout: Layout;
  label: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        "flex min-h-12 w-full items-center px-4 py-1 font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset",
        layout === "desktop"
          ? "justify-center border-t border-border text-body"
          : "mt-3 justify-center rounded-lg border border-border bg-card text-body-m shadow-card",
      )}
    >
      {label}
    </button>
  );
}

function releases(count: number): string {
  return formatCountOf(count, { one: "release", many: "releases" });
}

function LaterWeeks({
  after,
  lens,
  windows,
  layout,
  onPick,
}: {
  after: UseQueryResult<CalendarItemView[]>;
  lens: UpcomingLens;
  windows: Windows;
  layout: Layout;
  onPick: (pick: Pick) => void;
}) {
  const { isOpen, setOpen } = useOpenParts();
  const items = after.data?.filter((item) => keeps(lens, item)) ?? [];
  if (isOpen(PARTS.after)) {
    return (
      <QueryBand query={after} fallbackMessage="Could not load the 4 weeks after.">
        {() => (
          <Days days={upcomingDays(items)} now={windows.now} layout={layout} onPick={onPick} />
        )}
      </QueryBand>
    );
  }
  if (!after.isSuccess || items.length === 0) {
    return null;
  }
  return (
    <ShowMore
      layout={layout}
      label={`Show the 4 weeks after · ${releases(items.length)}`}
      onClick={() => setOpen(PARTS.after, true)}
    />
  );
}

function NothingComing({ lens }: { lens: UpcomingLens }) {
  const what = {
    all: "Nothing",
    episodes: "No episodes",
    movies: "No movies",
    albums: "No albums",
  };
  return (
    <p className="px-4 py-6 text-center text-body text-muted-foreground">
      {`${what[lens]} coming up`}
    </p>
  );
}

function PhoneWeeks({
  visible,
  after,
  lens,
  windows,
  onPick,
}: {
  visible: readonly CalendarItemView[];
  after: UseQueryResult<CalendarItemView[]>;
  lens: UpcomingLens;
  windows: Windows;
  onPick: (pick: Pick) => void;
}) {
  const { isOpen, setOpen } = useOpenParts();
  const { before, from } = splitAtDay(visible, addDays(windows.now, PHONE_FIRST_DAYS));
  const shown = isOpen(PARTS.rest) || from.length === 0;
  return (
    <>
      <Days
        days={upcomingDays(shown ? visible : before)}
        now={windows.now}
        layout="phone"
        onPick={onPick}
      />
      {shown ? (
        <LaterWeeks after={after} lens={lens} windows={windows} layout="phone" onPick={onPick} />
      ) : (
        <ShowMore
          layout="phone"
          label={`Show the rest of the 4 weeks · ${releases(from.length)}`}
          onClick={() => setOpen(PARTS.rest, true)}
        />
      )}
    </>
  );
}

/**
 * What the last 7 days still miss, the next 4 weeks by day (the phone's first week until
 * asked), then the 4 weeks after on request; a missing title's action opens the release
 * picker.
 */
export function UpcomingList({
  next,
  visible,
  past,
  after,
  lens,
  windows,
  layout,
}: {
  next: UseQueryResult<CalendarItemView[]>;
  visible: readonly CalendarItemView[];
  past: UseQueryResult<CalendarItemView[]>;
  after: UseQueryResult<CalendarItemView[]>;
  lens: UpcomingLens;
  windows: Windows;
  layout: Layout;
}) {
  const [pick, setPick] = useState<Pick | null>(null);
  const missing = stillMissing(past.data?.filter((item) => keeps(lens, item)) ?? []);
  const weeks = (
    <QueryBand
      query={next}
      loading={<ListSkeleton />}
      fallbackMessage="Could not load what is coming up."
    >
      {() =>
        visible.length === 0 ? (
          <NothingComing lens={lens} />
        ) : layout === "desktop" ? (
          <>
            <Days
              days={upcomingDays(visible)}
              now={windows.now}
              layout="desktop"
              onPick={setPick}
            />
            <LaterWeeks
              after={after}
              lens={lens}
              windows={windows}
              layout="desktop"
              onPick={setPick}
            />
          </>
        ) : (
          <PhoneWeeks
            visible={visible}
            after={after}
            lens={lens}
            windows={windows}
            onPick={setPick}
          />
        )
      }
    </QueryBand>
  );
  return (
    // The phone's margin collapses into its first day's, and keeps an error off the chips.
    <div className={layout === "desktop" ? "flex flex-col gap-4" : "mt-3 space-y-2"}>
      <QueryBand query={past} fallbackMessage="Could not load the last 7 days.">
        {() => null}
      </QueryBand>
      <div className={cn(layout === "desktop" && CARD_SURFACE)}>
        {missing.length > 0 ? (
          <div className={cn(layout === "desktop" && "border-b border-border")}>
            <Days days={upcomingDays(missing)} now={windows.now} layout={layout} onPick={setPick} />
          </div>
        ) : null}
        {weeks}
      </div>
      <ReleasePickerDialog
        target={pick?.target ?? null}
        subject={pick?.subject ?? ""}
        {...(pick ? { profileId: pick.profileId } : {})}
        onClose={() => setPick(null)}
      />
    </div>
  );
}
