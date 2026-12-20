import type { SeriesView } from "@/lib/api";
import { formatCount, formatCountOf, formatDayHeading } from "@/lib/format";
import { broadcastWord, episodeCode } from "@/lib/seriesMeta";
import { unreachable } from "@/lib/utils";
import type { Lens } from "@/hooks/useLibraryList";
import type { Thumb } from "@/components/primitives/artwork";

type SeriesLens = "all" | "missing" | "downloading" | "monitored" | "unmonitored";

function isMissingSeries(series: Pick<SeriesView, "state" | "monitored">): boolean {
  return series.monitored && series.state === "missing";
}

export const SERIES_LENSES: readonly [
  Lens<SeriesView, SeriesLens>,
  ...Lens<SeriesView, SeriesLens>[],
] = [
  { value: "all", label: "All", keeps: () => true },
  { value: "missing", label: "Missing", keeps: isMissingSeries },
  { value: "downloading", label: "Downloading", keeps: (s) => s.state === "downloading" },
  { value: "monitored", label: "Monitored", keeps: (s) => s.monitored },
  { value: "unmonitored", label: "Unmonitored", keeps: (s) => !s.monitored },
];

export function seriesMatches(series: SeriesView, needle: string): boolean {
  return (
    series.title.toLocaleLowerCase().includes(needle) ||
    (series.original_title ?? "").toLocaleLowerCase().includes(needle)
  );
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
  const left = a.next_airing ? Date.parse(a.next_airing.at) : Number.POSITIVE_INFINITY;
  const right = b.next_airing ? Date.parse(b.next_airing.at) : Number.POSITIVE_INFINITY;
  return left === right ? byTitle(a, b) : left - right;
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

/** What the table says when nothing is announced: "Ended" for an ended series, else "None announced". */
export function noAiringWord(series: Pick<SeriesView, "status">): string {
  return series.status === "ended" ? broadcastWord("ended") : "None announced";
}

/** "4 of 20". */
export function episodesWithFiles(series: SeriesView): string {
  return `${formatCount(series.downloaded_episodes)} of ${formatCount(series.total_episodes)}`;
}

/** The network and the season count: "Paramount+ · 2 seasons". */
export function networkAndSeasons(series: SeriesView): string {
  const seasons = formatCountOf(series.season_count, { one: "season", many: "seasons" });
  return series.network ? `${series.network} · ${seasons}` : seasons;
}

/** The page's one number: "4 series missing episodes · 8 with episodes coming". */
export function seriesSubtitle(series: readonly SeriesView[]): string {
  const missing = series.filter(isMissingSeries).length;
  const coming = series.filter((s) => s.next_airing).length;
  const lead =
    missing === 0
      ? "No monitored series is missing episodes"
      : `${formatCount(missing)} series missing episodes`;
  return coming === 0 ? lead : `${lead} · ${formatCount(coming)} with episodes coming`;
}
