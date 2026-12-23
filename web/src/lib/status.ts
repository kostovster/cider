import type {
  AdminRequestView,
  DownloadClientView,
  HardlinkStateView,
  RootFolderStateView,
  RootFolderView,
  ScanRootView,
  ScanStatusView,
  SearchResultView,
  SourceCauseView,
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
import { searchResultWord } from "@/lib/musicMeta";
import { type ProbeResult as NormalizedProbe } from "@/lib/normalizeProbe";
import type {
  EpisodesReadyView,
  MovieBrowseDetailView,
  MovieCardView,
  RequestView,
  SeriesBrowseDetailView,
} from "@/lib/requestApi";
import { chip, type ChipStatus, type Entry } from "@/lib/status/chip";
import {
  AWAITED_RELEASE,
  EPISODES,
  IN_CINEMAS,
  inCinemasSince,
  percentSuffix,
} from "@/lib/status/library";
import { unreachable } from "@/lib/utils";

export {
  type StatusTone,
  type ReasonTone,
  TONE_TEXT,
  type ChipStatus,
  factChip,
  BLOCKLISTED,
  CANT_EDIT,
  THIS_DEVICE,
} from "@/lib/status/chip";
export {
  libraryChip,
  isMissing,
  notMonitored,
  artistChip,
  albumChip,
  albumStateChip,
  seriesHolding,
  seriesChip,
  isDeleted,
  episodeChip,
  movieChip,
  inCinemasSince,
  releaseDayChip,
  AWAITED_RELEASE,
  KEEPS_ITS_FILE,
  BEST_QUALITY,
} from "@/lib/status/library";

/** The chip of a movie's portal page while it is out in cinemas alone: "In cinemas since 18 Dec". */
export function inCinemasChip(since: string, nowMs: number = Date.now()): ChipStatus {
  return chip(IN_CINEMAS.tone, inCinemasSince(since, nowMs));
}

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

export function readyText({ ready, aired }: Pick<EpisodesReadyView, "ready" | "aired">): string {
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

/** A scan review candidate an Adopt was refused for. */
export const REFUSED: ChipStatus = chip("failed", "Refused");

type RequestProgress =
  NonNullable<AdminRequestView["progress"]> | NonNullable<RequestView["progress"]>;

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
