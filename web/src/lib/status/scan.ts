import type { ScanRootView, ScanStatusView } from "@/lib/api";
import { formatCount, formatList } from "@/lib/format";
import { chip, type ChipStatus, type Entry } from "@/lib/status/chip";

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
