import type {
  DownloadClientView,
  HardlinkStateView,
  RootFolderStateView,
  RootFolderView,
  SourceCauseView,
} from "@/lib/api";
import { formatUnixDayMonth, upperFirst } from "@/lib/format";
import type { ProbeResult as NormalizedProbe } from "@/lib/normalizeProbe";
import { chip, type ChipStatus, type Entry } from "@/lib/status/chip";
import { unreachable } from "@/lib/utils";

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
