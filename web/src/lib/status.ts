/**
 * The status vocabulary: every status the UI shows is a `ChipStatus`, a tone and
 * its word, built here from what the server serves and rendered by `StatusChip`.
 */

import type {
  AdminRequestView,
  AlbumListItemView,
  ArtistView,
  DownloadClientView,
  EpisodeView,
  HardlinkStateView,
  LibraryState,
  MovieView,
  RootFolderStateView,
  RootFolderView,
  ScanRootView,
  ScanStatusView,
  SearchResultView,
  SeriesView,
  SourceCauseView,
  TrackView,
} from "@/lib/api";
import {
  formatAgo,
  formatCount,
  formatCountOf,
  formatDayHeading,
  formatDayMonth,
  formatList,
  formatUnixDayMonth,
  MS_PER_SECOND,
  unixToIso,
  upperFirst,
  wholePercent,
} from "@/lib/format";
import { searchResultWord, trackCountLabel } from "@/lib/musicMeta";
import type { ProbeResult as NormalizedProbe } from "@/lib/normalizeProbe";
import type {
  EpisodesReadyView,
  MovieBrowseDetailView,
  MovieCardView,
  RequestView,
  SeriesBrowseDetailView,
} from "@/lib/requestApi";
import { unreachable } from "@/lib/utils";

/** The six status tones. `off` (not monitored, disabled, not checked) draws a hollow dot. */
export type StatusTone = "available" | "missing" | "failed" | "downloading" | "upcoming" | "off";

/** How a settings row's reason line reads: a failure in red, or no failure (`off`) muted. */
export type ReasonTone = Extract<StatusTone, "failed" | "off">;

/** The text colour class of each status tone. */
export const TONE_TEXT: Readonly<Record<StatusTone, string>> = {
  available: "text-status-available",
  missing: "text-status-missing",
  failed: "text-status-failed",
  downloading: "text-status-downloading",
  upcoming: "text-status-upcoming",
  off: "text-muted-foreground",
};

declare const minted: unique symbol;

/** A status as its tone and its word. Only this module's mappers build one. */
export type ChipStatus = {
  readonly tone: StatusTone;
  readonly word: string;
  readonly [minted]: true;
};

function chip(tone: StatusTone, word: string): ChipStatus {
  return { tone, word } as ChipStatus;
}

type Entry = { readonly tone: StatusTone; readonly word: string };

type ServedState = LibraryState | TrackView["state"];

function percentSuffix(progress: number | null | undefined): string {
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

/** The chip of an artist's own page: how many of its releases are on disk, whole or in part. */
export function shelfChip(held: number): ChipStatus {
  return held === 0
    ? chip("off", "Nothing in your library yet")
    : chip("available", `${formatCount(held)} in your library`);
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

const EPISODES = { one: "episode", many: "episodes" } as const;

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

const IN_CINEMAS = { tone: "upcoming", word: "In cinemas" } as const satisfies Entry;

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

/** The chip of a movie's portal page while it is out in cinemas alone: "In cinemas since 18 Dec". */
export function inCinemasChip(since: string, nowMs: number = Date.now()): ChipStatus {
  return chip(IN_CINEMAS.tone, inCinemasSince(since, nowMs));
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

function readyText({ ready, aired }: Pick<EpisodesReadyView, "ready" | "aired">): string {
  const count = ready === aired ? "" : `${formatCount(ready)} of `;
  return `${count}${formatCountOf(aired, EPISODES)} ready`;
}

/**
 * When the next episode airs: "Next one Fri 25 Dec", or "Starts Fri 25 Dec" before the first;
 * `null` while none is dated.
 */
export function nextEpisodeText(
  { aired, next_airs_at: next }: Pick<EpisodesReadyView, "aired" | "next_airs_at">,
  nowMs: number = Date.now(),
): string | null {
  return next === null
    ? null
    : `${aired > 0 ? "Next one" : "Starts"} ${formatDayHeading(new Date(next), new Date(nowMs))}`;
}

/** The chip of what can be watched of a series or a season; `null` while nothing can. */
export function episodesReadyChip(episodes: EpisodesReadyView | null): ChipStatus | null {
  return episodes === null || episodes.ready === 0 ? null : chip("available", readyText(episodes));
}

const PORTAL_STATE = {
  have: { tone: "available", word: "In library" },
  partial: { tone: "available", word: "In library" },
  downloading: { tone: "downloading", word: "Downloading" },
  requested: { tone: "upcoming", word: "Requested" },
  in_library: { tone: "upcoming", word: "Coming" },
  missing: null,
} as const satisfies Record<MovieCardView["state"], Entry | null>;

/**
 * The chip of a portal title's served state, or `null` for a title with nothing to say. The
 * caller's own request reads You requested; `download_progress` adds the percent to
 * Downloading; a series held in part says how much, "8 of 9 ready".
 */
export function portalChip(
  title: Pick<MovieCardView, "state" | "requested_by_me" | "download_progress" | "episodes">,
): ChipStatus | null {
  const entry = PORTAL_STATE[title.state];
  if (entry === null) {
    return null;
  }
  if (title.state === "partial" && title.episodes !== null) {
    const { ready, aired } = title.episodes;
    return chip(entry.tone, `${formatCount(ready)} of ${formatCount(aired)} ready`);
  }
  if (title.state === "requested" && title.requested_by_me) {
    return chip(entry.tone, "You requested");
  }
  const percent = title.state === "downloading" ? percentSuffix(title.download_progress) : "";
  return chip(entry.tone, `${entry.word}${percent}`);
}

/**
 * The state of a portal series with no season left open: its title's chip, or Coming for
 * one served `missing`, every season of which then still wants an episode.
 */
export function closedSeriesChip(
  series: Pick<
    SeriesBrowseDetailView,
    "state" | "requested_by_me" | "download_progress" | "episodes"
  >,
): ChipStatus {
  return portalChip(series) ?? chip(PORTAL_STATE.in_library.tone, PORTAL_STATE.in_library.word);
}

/**
 * The note of a season in the portal series detail's season list, or `null` for a season with
 * nothing to say: how many of its episodes are ready, Requested, or Coming for a season that
 * still wants an episode.
 */
export function portalSeasonChip(
  season: Pick<
    SeriesBrowseDetailView["season_states"][number],
    "episodes" | "requested" | "wanted"
  >,
): ChipStatus | null {
  const ready = episodesReadyChip(season.episodes);
  if (ready !== null) {
    return ready;
  }
  if (season.requested) {
    return chip(PORTAL_STATE.requested.tone, PORTAL_STATE.requested.word);
  }
  if (season.wanted) {
    return chip(PORTAL_STATE.in_library.tone, PORTAL_STATE.in_library.word);
  }
  return null;
}

const HEALTH = {
  healthy: { tone: "available", word: "Healthy" },
  unhealthy: { tone: "failed", word: "Unhealthy" },
} as const satisfies Record<string, Entry>;

function isServedHealth(health: string): health is keyof typeof HEALTH {
  return Object.hasOwn(HEALTH, health);
}

/**
 * The chip of a connection's served health; `null` (never probed) reads Unknown, and
 * an unrecognised string keeps its own word on the missing tone.
 */
export function healthChip(health: string | null | undefined): ChipStatus {
  if (!health) {
    return chip("off", "Unknown");
  }
  if (isServedHealth(health)) {
    return chip(HEALTH[health].tone, HEALTH[health].word);
  }
  return chip("missing", upperFirst(health));
}

/** The chip of a `/test` probe: its message on the probe's tone. */
export function probeChip(result: NormalizedProbe): ChipStatus {
  const tone = result.ok ? "available" : result.cause === "slowed" ? "missing" : "failed";
  return chip(tone, result.message);
}

/** Where a connection check stands: nothing set up to check, running, or its probe's verdict. */
export type ConnectionCheck =
  | { readonly state: "unset" }
  | { readonly state: "checking" }
  | { readonly state: "probed"; readonly result: NormalizedProbe };

const CHECKING: ChipStatus = chip("off", "Checking");

const CONNECTION_WORDS = {
  server: { unset: "Not connected", ok: "Connected", failed: "Can't connect" },
  source: { unset: "Not set up", ok: "Healthy", failed: "Failing" },
} as const;

/**
 * The chip of a media server (`server`) or metadata source (`source`) on Settings ›
 * Media servers: a server not set up reads Not connected, a source Not set up.
 */
export function connectionChip(
  check: ConnectionCheck,
  kind: keyof typeof CONNECTION_WORDS,
): ChipStatus {
  const words = CONNECTION_WORDS[kind];
  switch (check.state) {
    case "unset":
      return chip(kind === "server" ? "off" : "missing", words.unset);
    case "checking":
      return CHECKING;
    case "probed":
      return check.result.ok ? chip("available", words.ok) : chip("failed", words.failed);
    default:
      return unreachable(check, `Unknown connection check: ${JSON.stringify(check)}`);
  }
}

/** A settings fact the page computes from its own reads (a count, a configured part). */
export function factChip(tone: "available" | "missing" | "failed", word: string): ChipStatus {
  return chip(tone, word);
}

/** A resource the operator switched off. */
export const DISABLED: ChipStatus = chip("off", "Disabled");

/** A download client whose queue cider cannot read. */
export const NOT_ANSWERING: ChipStatus = chip("failed", "Not answering");

/** The chip of a download client: whether cider reads its queue, else its health. */
export function clientChip(
  client: Pick<DownloadClientView, "enabled" | "health" | "unread_since">,
): ChipStatus {
  if (!client.enabled) {
    return DISABLED;
  }
  if (client.unread_since !== null) {
    return NOT_ANSWERING;
  }
  return client.health ? healthChip(client.health) : CHECKING;
}

const SIT_OUT = {
  rate_limited: { tone: "missing", word: "Slowed down" },
  timed_out: { tone: "failed", word: "Benched" },
  challenged: { tone: "missing", word: "Parked" },
  auth_refused: { tone: "failed", word: "Login refused" },
  unreachable: { tone: "failed", word: "Unreachable" },
  malformed: { tone: "failed", word: "Unreadable" },
  failed: { tone: "failed", word: "Unhealthy" },
  blocked: { tone: "failed", word: "Not allowed" },
} as const satisfies Record<SourceCauseView, Entry>;

/** The chip of an indexer sitting out the searches, by why it sits out. */
export function sitOutChip(cause: SourceCauseView): ChipStatus {
  return chip(SIT_OUT[cause].tone, SIT_OUT[cause].word);
}

/** A release on the download blocklist. */
export const BLOCKLISTED: ChipStatus = chip("failed", "Blocklisted");

/** A profile this client cannot edit (a kind or release type it does not know). */
export const CANT_EDIT: ChipStatus = chip("failed", "Can't edit");

/** A track that already holds a file, which a manual import leaves in place. */
export const KEEPS_ITS_FILE: ChipStatus = chip("available", "Keeps its file");

/** A scan review candidate an Adopt was refused for. */
export const REFUSED: ChipStatus = chip("failed", "Refused");

/** The session the operator is using now. */
export const THIS_DEVICE: ChipStatus = chip("available", "This device");

const HARDLINK = {
  linked: { tone: "available", word: "Hardlinks", short: "Hardlinks" },
  copies: { tone: "missing", word: "Imports copy", short: "Copies" },
  copies_accepted: { tone: "off", word: "Copies accepted", short: "Accepted" },
  untested: { tone: "off", word: "Not tested", short: "Not tested" },
} as const satisfies Record<HardlinkStateView, Entry & { readonly short: string }>;

/** How imports from one download client land in a root folder; `short` is the phone's word. */
export function hardlinkChip(
  state: HardlinkStateView,
  { short = false }: { short?: boolean } = {},
): ChipStatus {
  const entry = HARDLINK[state];
  return chip(entry.tone, short ? entry.short : entry.word);
}

// The worst check names the root: a copy nobody accepted, then a pair not tested.
const HARDLINK_RANK = [
  "copies",
  "untested",
  "copies_accepted",
  "linked",
] as const satisfies readonly HardlinkStateView[];

const ROOT_STATE = {
  ready: null,
  missing: { tone: "failed", word: "Not found" },
  refused: { tone: "failed", word: "No access" },
} as const satisfies Record<RootFolderStateView, Entry | null>;

/** Why cider cannot use a root folder; `null` while it can. */
export function rootStateChip(state: RootFolderStateView): ChipStatus | null {
  const entry = ROOT_STATE[state];
  return entry === null ? null : chip(entry.tone, entry.word);
}

/**
 * Why cider cannot use a root folder, else how imports land in it, from its worst check;
 * accepted copies carry the day they were accepted unless `dated` is false. `null` for a
 * usable root before any check covers it.
 */
export function rootFolderChip(
  folder: RootFolderView,
  { dated = true, nowMs = Date.now() }: { dated?: boolean; nowMs?: number } = {},
): ChipStatus | null {
  const unusable = rootStateChip(folder.state);
  if (unusable !== null) {
    return unusable;
  }
  const states = new Set(folder.hardlink.map((check) => check.state));
  const worst = HARDLINK_RANK.find((state) => states.has(state));
  if (worst === undefined) {
    return null;
  }
  const accepted = folder.copies_accepted_at;
  return worst === "copies_accepted" && accepted !== null && dated
    ? chip("off", `Copies, accepted ${formatUnixDayMonth(accepted, nowMs)}`)
    : hardlinkChip(worst);
}

const SCAN_STATE = {
  idle: { tone: "off", word: "Not run yet" },
  running: { tone: "downloading", word: "Running" },
  paused: { tone: "missing", word: "Paused" },
  completed: { tone: "available", word: "Completed" },
  cancelled: { tone: "off", word: "Cancelled" },
  failed: { tone: "failed", word: "Failed" },
} as const satisfies Record<string, Entry>;

function isServedScanState(state: string): state is keyof typeof SCAN_STATE {
  return Object.hasOwn(SCAN_STATE, state);
}

type ScanEnd = Pick<ScanStatusView, "state" | "roots">;

// A folder the scan passed over: `row` and `why` for one it saw nothing of, `rowLost` and
// `whyLost` for one that went away after some of it was scanned.
const SKIPPED = {
  not_found: {
    chip: "Folder not found",
    row: "Not found, skipped",
    rowLost: "Disappeared during the scan",
    why: (paths) => `${formatList(paths)} ${paths.length === 1 ? "was" : "were"} not found`,
    whyLost: (path) => `${path} disappeared during the scan`,
  },
  no_access: {
    chip: "No access",
    row: "No access, skipped",
    rowLost: "Access lost during the scan",
    why: (paths) => `cider has no access to ${formatList(paths)}`,
    whyLost: (path) => `cider lost access to ${path} during the scan`,
  },
} as const satisfies Partial<
  Record<
    ScanRootView["walk"]["phase"],
    {
      chip: string;
      row: string;
      rowLost: string;
      why: (paths: string[]) => string;
      whyLost: (path: string) => string;
    }
  >
>;

type SkippedPhase = keyof typeof SKIPPED;

const SKIPPED_PHASES = ["not_found", "no_access"] as const satisfies readonly SkippedPhase[];

/** Whether the scan passed over the root folder that stands at `walk`. */
export function isSkipped(
  walk: ScanRootView["walk"],
): walk is Extract<ScanRootView["walk"], { phase: SkippedPhase }> {
  return Object.hasOwn(SKIPPED, walk.phase);
}

/** The words of a root folder the scan passed over at `phase`, `done` units into it. */
export function skippedWord(phase: SkippedPhase, done: number): string {
  return done === 0 ? SKIPPED[phase].row : SKIPPED[phase].rowLost;
}

function skippedSentences(phase: SkippedPhase, roots: readonly ScanRootView[]): string[] {
  const skipped = roots.filter((root) => root.walk.phase === phase);
  const unseen = skipped.filter((root) => root.done === 0).map((root) => root.path);
  const lost = skipped
    .filter((root) => root.done > 0)
    .map(
      ({ path, done, total }) =>
        `${SKIPPED[phase].whyLost(path)}; ${formatCount(done)} of ${formatCount(total ?? done)} were scanned.`,
    );
  return unseen.length === 0
    ? lost
    : [
        `${SKIPPED[phase].why(unseen)}, so ${unseen.length === 1 ? "it was" : "they were"} not scanned.`,
        ...lost,
      ];
}

/** Why a completed library scan passed folders over, naming each; `null` when it scanned them all. */
export function skippedFolders({ state, roots }: ScanEnd): string | null {
  const sentences = SKIPPED_PHASES.flatMap((phase) => skippedSentences(phase, roots));
  return state !== "completed" || sentences.length === 0 ? null : sentences.join(" ");
}

/** The chip of a library scan: its served lifecycle state, or why it passed a folder over. */
export function scanChip({ state, roots }: ScanEnd): ChipStatus {
  if (!isServedScanState(state)) {
    throw new Error(`unknown scan state: ${state}`);
  }
  const phase = SKIPPED_PHASES.find((skipped) => roots.some((root) => root.walk.phase === skipped));
  return state !== "completed" || phase === undefined
    ? chip(SCAN_STATE[state].tone, SCAN_STATE[state].word)
    : chip("failed", SKIPPED[phase].chip);
}

type RequestProgress =
  NonNullable<AdminRequestView["progress"]> | NonNullable<RequestView["progress"]>;
type AwaitedRelease = NonNullable<
  Extract<RequestProgress, { kind: "waiting_for_release" }>["release"]
>;

const SEARCH_END = {
  grabbed: { tone: "downloading", word: "Grabbed" },
  no_results: { tone: "missing", word: "Nothing found" },
  all_identity_rejected: { tone: "missing", word: "Nothing found" },
  unconfirmed: { tone: "missing", word: "Nothing found" },
  all_refused: { tone: "missing", word: "Nothing found" },
  all_blocklisted: { tone: "missing", word: "Nothing found" },
  all_judged: { tone: "missing", word: "Nothing found" },
  no_capable_client: { tone: "missing", word: "Nothing found" },
  availability_blocked: { tone: "missing", word: "Nothing found" },
  sources_unavailable: { tone: "missing", word: "Not searched" },
  search_error: { tone: "failed", word: "Failed" },
  grab_error: { tone: "failed", word: "Failed" },
  unwanted_mid_search: { tone: "missing", word: "Nothing found" },
  unreached: { tone: "missing", word: "Nothing found" },
} as const satisfies Record<SearchResultView["reason"], Entry>;

/** An awaited release in a sentence: "digital release". */
export const AWAITED_RELEASE = {
  cinema: "cinema release",
  digital: "digital release",
  physical: "physical release",
  digital_and_physical: "digital and physical release",
} as const satisfies Record<AwaitedRelease, string>;

/**
 * A movie's next release: "Digital release on 19 Jan", or "No release date yet" while none is
 * known; `null` once every known one is out.
 */
export function nextReleaseText(
  next: MovieBrowseDetailView["next_release"],
  nowMs: number = Date.now(),
): string | null {
  if (next === null) {
    return null;
  }
  return next.release === null || next.on === null
    ? "No release date yet"
    : `${upperFirst(AWAITED_RELEASE[next.release])} on ${formatDayMonth(next.on, nowMs)}`;
}

/**
 * What a request's status line reports, for the order the queue lists it in:
 * `search_failed` is a movie whose last search found nothing it could grab.
 */
export type RequestCondition =
  | "pending"
  | "declined"
  | "approved"
  | "search_failed"
  | "not_in_library"
  | "searching"
  | "downloading"
  | "partly_ready"
  | "waiting_to_air"
  | "in_cinemas"
  | "waiting_for_release"
  | "release_undated"
  | "not_released"
  | "available"
  | "gone";

/** A request's status line and the condition it reports. */
export interface RequestLine {
  readonly status: ChipStatus;
  readonly condition: RequestCondition;
  /** What goes under the status, muted. */
  readonly detail: string | null;
  /** How far the download the line reports has got, 0 to 1. */
  readonly download: number | null;
}

function line({
  tone,
  word,
  condition,
  detail = null,
  download = null,
}: Entry & {
  readonly condition: RequestCondition;
  readonly detail?: string | null;
  readonly download?: number | null;
}): RequestLine {
  return { status: chip(tone, word), condition, detail, download };
}

const SEASONS = { one: "season", many: "seasons" } as const;

type Reading = Entry & {
  readonly sentence: string;
  readonly condition: RequestCondition;
  readonly download?: number;
};

function searchingReading(
  progress: Extract<RequestProgress, { kind: "searching" }>,
  nowMs: number,
): Reading {
  const searched =
    progress.last_search_at === null
      ? null
      : formatAgo(
          Math.floor(Date.parse(progress.last_search_at) / MS_PER_SECOND),
          nowMs,
        ).toLowerCase();
  if (progress.outcome === null) {
    const sentence = searched === null ? "Not searched yet" : `Searched ${searched}`;
    return { tone: "off", word: "Searching", sentence, condition: "searching" };
  }
  // The requester's answer names only how the search ended, without its releases.
  const reason = typeof progress.outcome === "string" ? progress.outcome : progress.outcome.reason;
  const ended = searchResultWord(reason);
  if (reason === "grabbed") {
    return {
      ...SEARCH_END[reason],
      sentence: searched === null ? ended : `${ended} ${searched}`,
      condition: "searching",
    };
  }
  return {
    ...SEARCH_END[reason],
    sentence: searched === null ? ended : `${ended}, searched ${searched}`,
    condition: "search_failed",
  };
}

function waitingReading({
  progress,
  year,
  nowMs,
}: {
  progress: Extract<RequestProgress, { kind: "waiting_for_release" }>;
  year: number | null | undefined;
  nowMs: number;
}): Reading {
  const release = progress.release === null ? "release" : AWAITED_RELEASE[progress.release];
  if (progress.on !== null) {
    return {
      tone: "upcoming",
      word: "Waiting",
      sentence: `Waiting for ${release} on ${formatDayMonth(progress.on, nowMs)}`,
      condition: "waiting_for_release",
    };
  }
  if (year != null && year > new Date(nowMs).getFullYear()) {
    return {
      tone: "off",
      word: "Not released",
      sentence: `Not released, expected ${year}`,
      condition: "not_released",
    };
  }
  return {
    tone: "upcoming",
    word: "Waiting",
    sentence: `Waiting for ${release}, no date yet`,
    condition: "release_undated",
  };
}

function toAirReading(
  progress: Extract<RequestProgress, { kind: "waiting_to_air" }>,
  nowMs: number,
): Reading {
  const sentence =
    nextEpisodeText({ aired: 0, next_airs_at: progress.on }, nowMs) ??
    "Waiting to air, no date yet";
  return { tone: "upcoming", word: "Waiting", sentence, condition: "waiting_to_air" };
}

function downloadingSentence(progress: number): string {
  return `Downloading, ${wholePercent(progress)}%`;
}

function reading({
  progress,
  year,
  nowMs,
}: {
  progress: Exclude<RequestProgress, { kind: "available" | "episodes" | "gone" }>;
  year: number | null | undefined;
  nowMs: number;
}): Reading {
  switch (progress.kind) {
    case "downloading":
      return {
        tone: "downloading",
        word: "Downloading",
        sentence: downloadingSentence(progress.progress),
        condition: "downloading",
        download: progress.progress,
      };
    case "waiting_for_release":
      return waitingReading({ progress, year, nowMs });
    case "in_cinemas":
      return {
        ...IN_CINEMAS,
        sentence: inCinemasSince(progress.since, nowMs),
        condition: "in_cinemas",
      };
    case "waiting_to_air":
      return toAirReading(progress, nowMs);
    case "searching":
      return searchingReading(progress, nowMs);
    default:
      return unreachable(progress, `Unhandled request progress: ${JSON.stringify(progress)}`);
  }
}

type OperatorRequest = Pick<
  AdminRequestView,
  "status" | "year" | "progress" | "library_id" | "decided_at"
>;
type OperatorProgress = NonNullable<AdminRequestView["progress"]>;
type PortalProgress = NonNullable<RequestView["progress"]>;

type RequestLineSubject =
  | { readonly audience: "operator"; readonly request: OperatorRequest }
  | {
      readonly audience: "requester";
      readonly request: Pick<RequestView, "status" | "year" | "progress">;
    };

function sinceDay(what: "Available" | "In library", day: string, nowMs: number): string {
  return `${what} since ${formatDayMonth(day, nowMs)}`;
}

const LOOKING = { tone: "off", condition: "searching" } as const;
const TO_AIR = { tone: "upcoming", condition: "waiting_to_air" } as const;

function readyCondition({ ready, aired }: { ready: number; aired: number }): RequestCondition {
  return ready === aired ? "available" : "partly_ready";
}

function approvedEpisodesLine({
  ready,
  aired,
  download_progress: download,
}: Extract<OperatorProgress, { kind: "episodes" }>): RequestLine {
  if (ready === 0) {
    return line({ ...LOOKING, word: "Searching" });
  }
  if (download !== null) {
    return line({
      tone: "downloading",
      word: "Downloading",
      condition: "downloading",
      download,
    });
  }
  return ready === aired
    ? line({ tone: "available", word: "Available", condition: "available" })
    : line({ tone: "missing", word: "Partly downloaded", condition: "partly_ready" });
}

function completedEpisodesLine({
  progress,
  decidedAt,
  nowMs,
}: {
  progress: Extract<OperatorProgress, { kind: "episodes" }>;
  decidedAt: number | null | undefined;
  nowMs: number;
}): RequestLine {
  const { ready, aired, next_airs_at: next, complete_seasons: seasons } = progress;
  if (ready === 0) {
    return next === null
      ? line({ ...LOOKING, word: "Searching" })
      : line({ ...TO_AIR, word: "Waiting" });
  }
  if (ready < aired || decidedAt == null) {
    const word = readyText(progress);
    return line({ tone: "available", word, condition: readyCondition(progress) });
  }
  return line({
    tone: "available",
    word: `${sinceDay("Available", unixToIso(decidedAt), nowMs)} · ${formatCountOf(seasons, SEASONS)}`,
    condition: "available",
  });
}

function portalEpisodesLine({
  progress,
  status,
  nowMs,
}: {
  progress: Extract<PortalProgress, { kind: "episodes" }>;
  status: RequestView["status"];
  nowMs: number;
}): RequestLine {
  const { ready, download_progress: download } = progress;
  const next = nextEpisodeText(progress, nowMs);
  if (ready > 0) {
    return line({
      tone: "available",
      word: readyText(progress),
      condition: readyCondition(progress),
      detail: download === null ? next : downloadingSentence(download),
      download,
    });
  }
  return status === "completed" && next !== null
    ? line({ ...TO_AIR, word: next })
    : line({ ...LOOKING, word: "Looking for it", detail: next });
}

const GONE = { tone: "off", word: "No longer in the library", condition: "gone" } as const;

function operatorLine({
  progress,
  request,
  nowMs,
}: {
  progress: OperatorProgress;
  request: OperatorRequest;
  nowMs: number;
}): RequestLine {
  switch (progress.kind) {
    case "available":
      return line({
        tone: "available",
        word: sinceDay("Available", progress.since, nowMs),
        condition: "available",
      });
    case "episodes":
      return request.status === "completed"
        ? completedEpisodesLine({ progress, decidedAt: request.decided_at, nowMs })
        : approvedEpisodesLine(progress);
    case "gone":
      return line(GONE);
    default:
      return line(reading({ progress, year: request.year, nowMs }));
  }
}

function portalLine({
  progress,
  request,
  nowMs,
}: {
  progress: PortalProgress;
  request: Pick<RequestView, "status" | "year">;
  nowMs: number;
}): RequestLine {
  switch (progress.kind) {
    case "available":
      return line({
        tone: "available",
        word: sinceDay("In library", progress.since, nowMs),
        condition: "available",
      });
    case "episodes":
      return portalEpisodesLine({ progress, status: request.status, nowMs });
    case "gone":
      return line(GONE);
    default: {
      const read = reading({ progress, year: request.year, nowMs });
      return line({ ...read, word: read.sentence });
    }
  }
}

function unservedLine(subject: RequestLineSubject): RequestLine | null {
  if (subject.audience === "requester") {
    return subject.request.status === "completed"
      ? null
      : line({ tone: "upcoming", word: "Approved", condition: "approved" });
  }
  return subject.request.library_id == null
    ? line({ tone: "missing", word: "Not in library", condition: "not_in_library" })
    : null;
}

/**
 * A request's status line: by its `status` while pending or declined, else from its served
 * `progress`, a sentence for the requester and one word for the operator (what a completed
 * request brought reads in full); with none served, Approved or, once completed, `null` for the
 * requester, Not in library or `null` for the operator.
 */
export function requestLine(
  subject: RequestLineSubject,
  nowMs: number = Date.now(),
): RequestLine | null {
  const { request } = subject;
  if (request.status === "pending") {
    return line({ tone: "upcoming", word: "Waiting for approval", condition: "pending" });
  }
  if (request.status === "declined") {
    return line({ tone: "failed", word: "Declined", condition: "declined" });
  }
  if (subject.audience === "operator" && subject.request.progress != null) {
    return operatorLine({ progress: subject.request.progress, request: subject.request, nowMs });
  }
  if (subject.audience === "requester" && subject.request.progress != null) {
    return portalLine({ progress: subject.request.progress, request: subject.request, nowMs });
  }
  return unservedLine(subject);
}

/** What a page says of a title, season or album served `best_quality_reached`. */
export const BEST_QUALITY = "Best quality reached";
