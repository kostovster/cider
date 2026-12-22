import type { CalendarItem, CalendarItemView, LibraryState } from "@/lib/api";
import { dayKey, isSameDay, startOfDay } from "@/lib/calendarDates";
import {
  formatClockOf,
  formatCount,
  formatCountOf,
  formatDayMonth,
  lowerFirst,
} from "@/lib/format";
import { RELEASE_LINE } from "@/lib/movieMeta";
import { releaseTypeSingularLabel } from "@/lib/musicMeta";
import { seasonName } from "@/lib/seasons";
import { episodeCode } from "@/lib/seriesMeta";
import { AWAITED_RELEASE, inCinemasSince, libraryChip, type ChipStatus } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { unreachable } from "@/lib/utils";

/** The days ahead Upcoming lists, as the calendar feed carries them. */
export const UPCOMING_DAYS = 28;

/** A filter chip of the Upcoming list: every release, or one kind. */
export type UpcomingLens = "all" | "episodes" | "movies" | "albums";

type Episode = CalendarItem<"episode">;

/**
 * One row of the list: a release, or a drop (two or more episodes of one season
 * airing on the same day), listed as one row.
 */
export type UpcomingRow =
  | { readonly kind: "episode"; readonly item: Episode }
  | { readonly kind: "drop"; readonly episodes: readonly [Episode, Episode, ...Episode[]] }
  | { readonly kind: "movie"; readonly item: CalendarItem<"movie"> }
  | { readonly kind: "album"; readonly item: CalendarItem<"album"> };

/** One local day of the list and its rows, in the order the calendar serves them. */
export interface UpcomingDay {
  readonly day: Date;
  readonly rows: readonly UpcomingRow[];
}

const LENS_KIND: Record<Exclude<UpcomingLens, "all">, CalendarItemView["kind"]> = {
  episodes: "episode",
  movies: "movie",
  albums: "album",
};

export function keeps(lens: UpcomingLens, item: CalendarItemView): boolean {
  return lens === "all" || LENS_KIND[lens] === item.kind;
}

function itemDate(item: CalendarItemView): Date {
  return new Date(item.kind === "episode" ? (item.episode.aired_at ?? "") : item.date);
}

function rowsOf(items: readonly CalendarItemView[]): UpcomingRow[] {
  const drops = new Map<string, { first: Episode; more: Episode[] }>();
  const order: (string | UpcomingRow)[] = [];
  for (const item of items) {
    if (item.kind !== "episode") {
      order.push(item.kind === "movie" ? { kind: "movie", item } : { kind: "album", item });
      continue;
    }
    const key = `${item.series.id}:${item.season_number}`;
    const drop = drops.get(key);
    if (drop) {
      drop.more.push(item);
    } else {
      drops.set(key, { first: item, more: [] });
      order.push(key);
    }
  }
  return order.flatMap((entry): UpcomingRow[] => {
    if (typeof entry !== "string") {
      return [entry];
    }
    const drop = drops.get(entry);
    if (!drop) {
      return [];
    }
    const [second, ...rest] = drop.more;
    return [
      second === undefined
        ? { kind: "episode", item: drop.first }
        : { kind: "drop", episodes: [drop.first, second, ...rest] },
    ];
  });
}

/** The items by local day, each day's episodes of one season on that day as one drop. */
export function upcomingDays(items: readonly CalendarItemView[]): UpcomingDay[] {
  const days = new Map<string, { day: Date; items: CalendarItemView[] }>();
  for (const item of items) {
    const date = itemDate(item);
    const key = dayKey(date);
    const day = days.get(key);
    if (day) {
      day.items.push(item);
    } else {
      days.set(key, { day: startOfDay(date), items: [item] });
    }
  }
  return [...days.values()].map(({ day, items: dayItems }) => ({ day, rows: rowsOf(dayItems) }));
}

/** A stable key for the row. */
export function rowKey(row: UpcomingRow): string {
  switch (row.kind) {
    case "episode":
      return `episode-${row.item.episode.id}`;
    case "drop":
      return `drop-${row.episodes[0].episode.id}`;
    case "movie":
      return `movie-${row.item.movie.id}-${row.item.release}`;
    case "album":
      return `album-${row.item.id}`;
    default:
      return unreachable(row, `unknown row: ${String(row)}`);
  }
}

/** The page the row opens. */
export function rowLink(row: UpcomingRow): string {
  switch (row.kind) {
    case "episode":
      return titlePath("series", row.item.series.id, { episode: row.item.episode.id });
    case "drop":
      return titlePath("series", row.episodes[0].series.id);
    case "movie":
      return titlePath("movie", row.item.movie.id);
    case "album":
      return titlePath("album", row.item.id);
    default:
      return unreachable(row, `unknown row: ${String(row)}`);
  }
}

const STATE_ORDER: readonly LibraryState[] = ["downloading", "missing", "upcoming", "available"];

function rowState(row: UpcomingRow): LibraryState {
  switch (row.kind) {
    case "episode":
      return row.item.episode.state;
    case "drop": {
      const states = new Set(row.episodes.map(({ episode }) => episode.state));
      return STATE_ORDER.find((state) => states.has(state)) ?? row.episodes[0].episode.state;
    }
    case "movie":
      return row.item.movie.state;
    case "album":
      return row.item.state;
    default:
      return unreachable(row, `unknown row: ${String(row)}`);
  }
}

function onlyInCinemas(row: UpcomingRow): boolean {
  return row.kind === "movie" && row.item.movie.only_in_cinemas_since !== null;
}

/**
 * The row's state, or `null` where it says no more than that the release is coming: an
 * upcoming one, or a movie out in cinemas alone. A drop's is the first of its episodes'
 * states in the order downloading, missing, upcoming, available.
 */
export function rowChip(row: UpcomingRow): ChipStatus | null {
  const state = rowState(row);
  return state === "upcoming" || onlyInCinemas(row) ? null : libraryChip(state);
}

/** The row's title: the series, the movie, or the artist and the album. */
export function rowTitle(row: UpcomingRow): string {
  switch (row.kind) {
    case "episode":
      return row.item.series.title;
    case "drop":
      return row.episodes[0].series.title;
    case "movie":
      return row.item.movie.title;
    case "album":
      return `${row.item.artist_name} · ${row.item.title}`;
    default:
      return unreachable(row, `unknown row: ${String(row)}`);
  }
}

type Opening = NonNullable<CalendarItem<"movie">["search"]>;
type AwaitedRelease = Extract<Opening, { kind: "on" }>["release"];

function awaitedPhrase(release: AwaitedRelease): string {
  return release === "cinema" ? "when it reaches cinemas" : `with its ${AWAITED_RELEASE[release]}`;
}

function lastSearched(
  at: string | null | undefined,
  { now, todayAs }: { now: Date; todayAs: "clock" | "word" },
) {
  if (!at) {
    return null;
  }
  const date = new Date(at);
  if (!isSameDay(date, now)) {
    return `last searched ${formatDayMonth(at, now.getTime())}`;
  }
  return `last searched ${todayAs === "clock" ? formatClockOf(date) : "today"}`;
}

function searchPhrase(item: CalendarItem<"movie">, now: Date): string {
  const { search } = item;
  if (search === null) {
    return "you already have it";
  }
  switch (search.kind) {
    case "open": {
      const searched = lastSearched(item.movie.last_search_at, { now, todayAs: "word" });
      return searched
        ? `cider already searches for it, ${searched}`
        : "cider already searches for it";
    }
    case "on":
      return isSameDay(new Date(search.at), new Date(item.date))
        ? "searching starts that day"
        : `searching starts ${formatDayMonth(search.at, now.getTime())}, ${awaitedPhrase(search.release)}`;
    case "undated":
      return "searching starts once a release date is known";
    default:
      return unreachable(search, `unknown search opening: ${String(search)}`);
  }
}

function searchedWhileMissing(item: CalendarItem<"movie">): boolean {
  return (
    item.movie.state === "missing" &&
    item.movie.only_in_cinemas_since === null &&
    item.search?.kind === "open"
  );
}

function releasePhrase({ movie, release }: CalendarItem<"movie">, now: Date): string {
  if (movie.only_in_cinemas_since === null) {
    return RELEASE_LINE[release];
  }
  const since = inCinemasSince(movie.only_in_cinemas_since, now.getTime());
  return release === "cinema" ? since : `${RELEASE_LINE[release]} · ${lowerFirst(since)}`;
}

function episodeLine(
  { season_number, episode, series }: Episode,
  { network }: { network: boolean },
): string {
  return [episodeCode(season_number, episode.number), episode.title || `Episode ${episode.number}`]
    .concat(network && series.network ? [series.network] : [])
    .join(" · ");
}

/**
 * The line under the row's title: what comes out, and when cider searches for it;
 * `network: false` leaves out an episode's or a drop's network.
 */
export function rowLine(
  row: UpcomingRow,
  { now = new Date(), network = true }: { now?: Date; network?: boolean } = {},
): string {
  switch (row.kind) {
    case "episode":
      return episodeLine(row.item, { network });
    case "drop": {
      const [{ season_number, season_episode_count, series }] = row.episodes;
      const count = formatCount(row.episodes.length);
      const whole = row.episodes.length === season_episode_count;
      return [seasonName(season_number), `${whole ? "all " : ""}${count} episodes`]
        .concat(network && series.network ? [series.network] : [])
        .join(" · ");
    }
    case "movie":
      // A missing movie's search phrase is its reason, which `rowReason` gives.
      return searchedWhileMissing(row.item)
        ? releasePhrase(row.item, now)
        : `${releasePhrase(row.item, now)} · ${searchPhrase(row.item, now)}`;
    case "album": {
      const { release_type, track_count, monitored } = row.item;
      return [releaseTypeSingularLabel(release_type)]
        .concat(
          track_count > 0 ? [formatCountOf(track_count, { one: "track", many: "tracks" })] : [],
        )
        .concat(monitored ? ["monitored automatically"] : [])
        .join(" · ");
    }
    default:
      return unreachable(row, `unknown row: ${String(row)}`);
  }
}

function airedWhen(airedAt: string, now: Date): string {
  const aired = new Date(airedAt);
  return isSameDay(aired, now) ? "aired today" : `aired ${formatDayMonth(airedAt, now.getTime())}`;
}

/**
 * Why a missing row is still missing: an aired episode's air day and when cider last
 * searched for it (`short`: the air day alone), or a missing movie's search phrase;
 * `null` for a movie out in cinemas alone, whose line says it.
 */
export function rowReason(
  row: UpcomingRow,
  { now = new Date(), short = false }: { now?: Date; short?: boolean } = {},
): string | null {
  if (row.kind === "movie") {
    return searchedWhileMissing(row.item) ? searchPhrase(row.item, now) : null;
  }
  if (
    row.kind !== "episode" ||
    row.item.episode.state !== "missing" ||
    !row.item.episode.aired_at
  ) {
    return null;
  }
  const aired = airedWhen(row.item.episode.aired_at, now);
  if (short) {
    return aired;
  }
  const searched =
    lastSearched(row.item.last_search_at, { now, todayAs: "clock" }) ?? "not searched yet";
  return `${aired} · ${searched}`;
}

/**
 * A phone row's line under its title, and what follows its state word: a missing row's
 * short reason, else a drop's network. The line keeps the network of a row that shows no
 * state, and leaves it out when the state line carries either.
 */
export function phoneLines(
  row: UpcomingRow,
  now: Date = new Date(),
): { readonly line: string; readonly afterState: string | null } {
  if (rowChip(row) === null) {
    return { line: rowLine(row, { now }), afterState: null };
  }
  const reason = rowReason(row, { now, short: true });
  const network = row.kind === "drop" ? row.episodes[0].series.network : null;
  const afterState = reason ?? (network || null);
  return { line: rowLine(row, { now, network: afterState === null }), afterState };
}

function counted(
  count: number,
  { one, many, what }: { one: string; many: string; what: string },
): string[] {
  return count > 0 ? [`${formatCountOf(count, { one, many })} ${what}`] : [];
}

/** The episodes among `items` that arrived: they hold their file. */
export function arrivedCount(items: readonly CalendarItemView[]): number {
  return items.filter((item) => item.kind === "episode" && item.episode.has_file).length;
}

/** The items that come out before `day`'s local midnight, and the rest, each in the served order. */
export function splitAtDay(
  items: readonly CalendarItemView[],
  day: Date,
): { readonly before: CalendarItemView[]; readonly from: CalendarItemView[] } {
  const cut = startOfDay(day).getTime();
  return {
    before: items.filter((item) => itemDate(item).getTime() < cut),
    from: items.filter((item) => itemDate(item).getTime() >= cut),
  };
}

/**
 * What came out in a past window: "3 episodes arrived · 1 movie reached cinemas"; `short`
 * counts movies and albums without their verb ("3 episodes arrived · 1 movie").
 */
export function pastSummary(
  items: readonly CalendarItemView[],
  { short = false }: { short?: boolean } = {},
): string {
  const episodes = items.filter((item): item is Episode => item.kind === "episode");
  const movies = items.filter((item) => item.kind === "movie");
  const arrived = arrivedCount(items);
  const cinemas = movies.filter((item) => item.release === "cinema").length;
  const missing = counted(episodes.length - arrived, {
    one: "episode",
    many: "episodes",
    what: "still missing",
  });
  const albums = items.length - episodes.length - movies.length;
  if (short) {
    return [
      ...counted(arrived, { one: "episode", many: "episodes", what: "arrived" }),
      ...missing,
      ...(movies.length > 0
        ? [formatCountOf(movies.length, { one: "movie", many: "movies" })]
        : []),
      ...(albums > 0 ? [formatCountOf(albums, { one: "album", many: "albums" })] : []),
    ].join(" · ");
  }
  return [
    ...counted(arrived, { one: "episode", many: "episodes", what: "arrived" }),
    ...missing,
    ...counted(cinemas, { one: "movie", many: "movies", what: "reached cinemas" }),
    ...counted(movies.length - cinemas, { one: "movie", many: "movies", what: "released" }),
    ...counted(albums, {
      one: "album",
      many: "albums",
      what: "released",
    }),
  ].join(" · ");
}
