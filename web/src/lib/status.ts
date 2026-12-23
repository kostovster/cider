import type { AdminRequestView, ScanRootView, ScanStatusView, SearchResultView } from "@/lib/api";
import {
  formatAgo,
  formatCount,
  formatCountOf,
  formatDayMonth,
  formatList,
  MS_PER_SECOND,
  unixToIso,
  wholePercent,
} from "@/lib/format";
import { searchResultWord } from "@/lib/musicMeta";
import type { RequestView } from "@/lib/requestApi";
import { chip, type ChipStatus, type Entry } from "@/lib/status/chip";
import { AWAITED_RELEASE, IN_CINEMAS, inCinemasSince } from "@/lib/status/library";
import { nextEpisodeText, readyText } from "@/lib/status/portal";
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
export {
  inCinemasChip,
  nextReleaseText,
  nextEpisodeText,
  episodesReadyChip,
  portalChip,
  closedSeriesChip,
  portalSeasonChip,
} from "@/lib/status/portal";
export {
  healthChip,
  probeChip,
  type ConnectionCheck,
  connectionChip,
  DISABLED,
  NOT_ANSWERING,
  clientChip,
  sitOutChip,
  hardlinkChip,
  rootStateChip,
  rootFolderChip,
} from "@/lib/status/connections";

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
