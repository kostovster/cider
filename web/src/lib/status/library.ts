import type {
  AlbumListItemView,
  ArtistView,
  EpisodeView,
  LibraryState,
  MovieView,
  SeriesView,
  TrackView,
} from "@/lib/api";
import { formatCount, formatCountOf, formatDayMonth, wholePercent } from "@/lib/format";
import { trackCountLabel } from "@/lib/musicMeta";
import { chip, type ChipStatus, type Entry } from "@/lib/status/chip";

type ServedState = LibraryState | TrackView["state"];

export function percentSuffix(progress: number | null | undefined): string {
  return progress == null ? "" : ` ${wholePercent(progress)}%`;
}

const SERVED_STATE = {
  available: { tone: "available", word: "Available" },
  missing: { tone: "missing", word: "Missing" },
  downloading: { tone: "downloading", word: "Downloading" },
  upcoming: { tone: "upcoming", word: "Upcoming" },
  optional: { tone: "off", word: "Optional" },
} as const satisfies Record<ServedState, Entry>;

/**
 * The chip of a served library `state`. `word` replaces the state's own word; `progress`
 * (0–1) adds the percent to a downloading state's word.
 */
export function libraryChip(
  state: ServedState,
  { word, progress }: { word?: string; progress?: number | null } = {},
): ChipStatus {
  const entry = SERVED_STATE[state];
  const percent = state === "downloading" ? percentSuffix(progress) : "";
  return chip(entry.tone, word ?? `${entry.word}${percent}`);
}

/**
 * Whether cider looks for something of the title: monitored, and served `missing`, a
 * state that by itself says nothing about being monitored. In a list, the chip of an
 * artist, an album or a series is amber only while this holds.
 */
export function isMissing(item: { state: LibraryState; monitored: boolean }): boolean {
  return item.monitored && item.state === "missing";
}

const NOT_MONITORED = "Not monitored";

/** What a list's small line says of a title that is not monitored, else `null`. */
export function notMonitored({ monitored }: { monitored: boolean }): string | null {
  return monitored ? null : NOT_MONITORED;
}

const COMPLETE = { word: "Complete" } as const;

/**
 * The chip of an artist by its albums: its download, "2 incomplete" for its missing ones,
 * else Complete or "17 of 18 complete" of the ones it holds; `null` when it holds none and
 * none is missing or downloading.
 */
export function artistChip(
  artist: Pick<
    ArtistView,
    "state" | "held_album_count" | "complete_album_count" | "missing_albums"
  >,
  { progress }: { progress: number | null },
): ChipStatus | null {
  const { held_album_count: held, complete_album_count: complete } = artist;
  if (artist.state === "downloading") {
    return libraryChip("downloading", { progress });
  }
  if (artist.missing_albums.length > 0) {
    return libraryChip("missing", {
      word: `${formatCount(artist.missing_albums.length)} incomplete`,
    });
  }
  if (held === 0) {
    return null;
  }
  return libraryChip(
    "available",
    complete === held
      ? COMPLETE
      : { word: `${formatCount(complete)} of ${formatCount(held)} complete` },
  );
}

type AlbumStatus = Pick<
  AlbumListItemView,
  "state" | "monitored" | "have_track_count" | "track_count" | "released_at"
>;

function isHeldInPart(album: AlbumStatus): boolean {
  return 0 < album.have_track_count && album.have_track_count < album.track_count;
}

// Of an album held whole, not at all, or downloading.
function albumEntry(
  album: AlbumStatus,
  { progress, nowMs }: { progress: number | null; nowMs: number },
): ChipStatus {
  if (album.state === "downloading") {
    return libraryChip("downloading", { progress });
  }
  if (album.have_track_count > 0) {
    return libraryChip("available", COMPLETE);
  }
  if (isMissing(album)) {
    return libraryChip("missing");
  }
  if (album.monitored && album.released_at && Date.parse(album.released_at) > nowMs) {
    return libraryChip("upcoming");
  }
  if (album.monitored && album.track_count === 0) {
    return libraryChip("upcoming", { word: "No track list yet" });
  }
  return chip("off", "Not in library");
}

/**
 * The chip of an album: its download, what it holds ("Complete", "12 of 13 tracks"), or with
 * nothing on disk Missing, Upcoming before its release, No track list yet, or Not in library
 * when cider seeks none of it.
 */
export function albumChip(
  album: AlbumStatus,
  { progress, nowMs = Date.now() }: { progress: number | null; nowMs?: number },
): ChipStatus {
  return album.state !== "downloading" && isHeldInPart(album)
    ? libraryChip(isMissing(album) ? "missing" : "available", {
        word: `${formatCount(album.have_track_count)} of ${trackCountLabel(album.track_count)}`,
      })
    : albumEntry(album, { progress, nowMs });
}

/** The one state word of an album's own page: Missing while it is held in part, else its chip's. */
export function albumStateChip(
  album: AlbumStatus,
  { progress, nowMs = Date.now() }: { progress: number | null; nowMs?: number },
): ChipStatus {
  return album.state !== "downloading" && isHeldInPart(album)
    ? libraryChip("missing")
    : albumEntry(album, { progress, nowMs });
}

export const EPISODES = { one: "episode", many: "episodes" } as const;

/** How many of its episodes a series holds, the specials not counted: "Complete", "1 of 39 episodes". */
export function seriesHolding(
  series: Pick<SeriesView, "downloaded_episodes" | "total_episodes">,
): string {
  const { downloaded_episodes: held, total_episodes: total } = series;
  if (total === 0) {
    return "No episodes yet";
  }
  return held === total
    ? COMPLETE.word
    : `${formatCount(held)} of ${formatCountOf(total, EPISODES)}`;
}

/**
 * The chip of a series: its download, Upcoming with only episodes to air, else how many of
 * its episodes it holds, the specials not counted.
 */
export function seriesChip(
  series: Pick<SeriesView, "state" | "monitored" | "downloaded_episodes" | "total_episodes">,
  { progress }: { progress: number | null },
): ChipStatus {
  const { downloaded_episodes: held, total_episodes: total } = series;
  if (series.state === "downloading") {
    return libraryChip("downloading", { progress });
  }
  if (held === 0 && total > 0 && series.monitored && series.state === "upcoming") {
    return libraryChip("upcoming");
  }
  // A missing special alone is served `missing` too, and must not turn a "Complete" amber.
  if (held < total && isMissing(series)) {
    return chip("missing", seriesHolding(series));
  }
  return chip(held === 0 ? "off" : "available", seriesHolding(series));
}

type EpisodeStatus = Pick<EpisodeView, "state" | "monitored" | "has_file" | "removal">;

/** Whether an episode's file was deleted and cider is not getting it again. */
export function isDeleted(episode: EpisodeStatus): boolean {
  return !episode.monitored && episode.state === "missing" && episode.removal !== null;
}

/**
 * The chip of an episode's file: for an unmonitored episode with no file and none downloading
 * Deleted once it aired and held one, else Not monitored; for any other its served state.
 */
export function episodeChip(episode: EpisodeStatus): ChipStatus {
  if (episode.has_file || episode.monitored || episode.state === "downloading") {
    return libraryChip(episode.state);
  }
  return chip("off", isDeleted(episode) ? "Deleted" : NOT_MONITORED);
}

export const IN_CINEMAS = { tone: "upcoming", word: "In cinemas" } as const satisfies Entry;

/** The chip of a movie: In cinemas while it is out there alone, else its served state's. */
export function movieChip(
  movie: Pick<MovieView, "state" | "only_in_cinemas_since">,
  { progress = null }: { progress?: number | null } = {},
): ChipStatus {
  return movie.only_in_cinemas_since === null
    ? libraryChip(movie.state, { progress })
    : chip(IN_CINEMAS.tone, IN_CINEMAS.word);
}

/** Since when a movie is out in cinemas alone: "In cinemas since 18 Dec". */
export function inCinemasSince(since: string, nowMs: number = Date.now()): string {
  return `${IN_CINEMAS.word} since ${formatDayMonth(since, nowMs)}`;
}

/**
 * The chip of a movie held for its release: the day searching starts on the
 * upcoming tone, or "No date" while no date is known.
 */
export function releaseDayChip(
  gate: NonNullable<MovieView["release_gate"]>,
  nowMs: number = Date.now(),
): ChipStatus {
  return gate.opens_at === null
    ? chip("off", "No date")
    : chip("upcoming", formatDayMonth(gate.opens_at, nowMs));
}

type AwaitedRelease = NonNullable<NonNullable<MovieView["release_gate"]>["release"]>;

/** An awaited release in a sentence: "digital release". */
export const AWAITED_RELEASE = {
  cinema: "cinema release",
  digital: "digital release",
  physical: "physical release",
  digital_and_physical: "digital and physical release",
} as const satisfies Record<AwaitedRelease, string>;

/** A track that already holds a file, which a manual import leaves in place. */
export const KEEPS_ITS_FILE: ChipStatus = chip("available", "Keeps its file");

/** What a page says of a title, season or album served `best_quality_reached`. */
export const BEST_QUALITY = "Best quality reached";
