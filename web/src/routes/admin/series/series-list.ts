import type { SeriesView } from "@/lib/api";
import { formatCount, formatCountOf, formatDayHeading } from "@/lib/format";
import type { SearchedName } from "@/lib/names";
import { seasonName } from "@/lib/seasons";
import { broadcastWord, episodeCode } from "@/lib/seriesMeta";
import { isMissing } from "@/lib/status/library";
import { unreachable } from "@/lib/utils";
import type { Lens } from "@/hooks/useLibraryList";
import type { Thumb } from "@/components/primitives/artwork";

type SeriesLens = "all" | "on-disk" | "missing" | "downloading" | "monitored" | "unmonitored";

export const SERIES_LENSES: readonly [
  Lens<SeriesView, SeriesLens>,
  ...Lens<SeriesView, SeriesLens>[],
] = [
  { value: "all", label: "All", keeps: () => true },
  { value: "on-disk", label: "On disk", keeps: (s) => s.downloaded_episodes > 0 },
  { value: "missing", label: "Missing", keeps: isMissing },
  { value: "downloading", label: "Downloading", keeps: (s) => s.state === "downloading" },
  { value: "monitored", label: "Monitored", keeps: (s) => s.monitored },
  { value: "unmonitored", label: "Not monitored", keeps: (s) => !s.monitored },
];

export function seriesNames(series: SeriesView): SearchedName {
  return { title: series.title, also: series.original_title };
}

export const SERIES_SORTS = [
  { value: "next-airing", label: "Next airing" },
  { value: "title", label: "Title" },
  { value: "added", label: "Date added" },
  { value: "year", label: "Year" },
] as const;

export type SeriesSort = (typeof SERIES_SORTS)[number]["value"];

function byTitle(a: SeriesView, b: SeriesView): number {
  return a.title.localeCompare(b.title);
}

function byNextAiring(a: SeriesView, b: SeriesView): number {
  if (a.next_airing && b.next_airing) {
    return Date.parse(a.next_airing.at) - Date.parse(b.next_airing.at) || byTitle(a, b);
  }
  const rank = (series: SeriesView) => {
    if (series.next_airing) {
      return 0;
    }
    return series.announced_season === null ? 2 : 1;
  };
  return rank(a) - rank(b) || byTitle(a, b);
}

export function sortSeries(series: readonly SeriesView[], sort: SeriesSort): SeriesView[] {
  const copy = [...series];
  switch (sort) {
    case "next-airing":
      return copy.sort(byNextAiring);
    case "title":
      return copy.sort(byTitle);
    case "added":
      return copy.sort((a, b) => Date.parse(b.added_at) - Date.parse(a.added_at));
    case "year":
      return copy.sort((a, b) => (b.year ?? 0) - (a.year ?? 0) || byTitle(a, b));
    default:
      return unreachable(sort, `Unhandled sort: ${String(sort)}`);
  }
}

export function seriesThumb(series: SeriesView): Thumb {
  return { shape: "poster", src: series.poster_url ?? null, alt: "", fallback: "tv" };
}

/** The next airing as the table cell reads it: "Fri 13 Nov · S2E9". */
export function nextAiringCell(next: NonNullable<SeriesView["next_airing"]>, now: Date): string {
  return `${formatDayHeading(new Date(next.at), now)} · ${episodeCode(next.season_number, next.episode_number)}`;
}

/** The next airing as a phone row reads it: "S2E9 · Fri 13 Nov". */
export function nextAiringLine(next: NonNullable<SeriesView["next_airing"]>, now: Date): string {
  return `${episodeCode(next.season_number, next.episode_number)} · ${formatDayHeading(new Date(next.at), now)}`;
}

/** An announced season as the list reads it: "Season 5, no date"; `null` with none. */
export function announcedWord(series: Pick<SeriesView, "announced_season">): string | null {
  return series.announced_season === null
    ? null
    : `${seasonName(series.announced_season)}, no date`;
}

/**
 * What the table says of a series with no episode dated to air: its announced season, else
 * "Ended" for an ended series, else "None announced".
 */
export function noAiringWord(series: Pick<SeriesView, "status" | "announced_season">): string {
  return (
    announcedWord(series) ?? (series.status === "ended" ? broadcastWord("ended") : "None announced")
  );
}

export function seasonsLabel(series: Pick<SeriesView, "season_count">): string {
  return formatCountOf(series.season_count, { one: "season", many: "seasons" });
}

/** The page's one number: "4 series missing episodes · 8 with episodes coming". */
export function seriesSubtitle(series: readonly SeriesView[]): string {
  const missing = series.filter(isMissing).length;
  const coming = series.filter((s) => s.next_airing).length;
  const lead =
    missing === 0
      ? "No monitored series is missing episodes"
      : `${formatCount(missing)} series missing episodes`;
  return coming === 0 ? lead : `${lead} · ${formatCount(coming)} with episodes coming`;
}
