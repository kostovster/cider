import type {
  DownloadClientView,
  IndexerView,
  SkippedSourceView,
  SourceCauseView,
} from "@/lib/api";
import {
  MS_PER_SECOND,
  formatAgo,
  formatClock,
  formatCount,
  formatCountOf,
  formatUnixDayMonth,
  formatUnixDayTime,
  isToday,
  lowerFirst,
  upperFirst,
} from "@/lib/format";
import type { ReasonTone } from "@/lib/status/chip";
import { unreachable } from "@/lib/utils";

export const DOWNLOAD_CLIENT_KIND_VALUES = [
  "qbittorrent",
  "sabnzbd",
  "nzbget",
  "soulseek",
] as const;

export type DownloadClientKind = (typeof DOWNLOAD_CLIENT_KIND_VALUES)[number];

const SOULSEEK = "soulseek";
const UNHEALTHY = "unhealthy";
const FORM_LOGIN = "form_login";

type SitOut = NonNullable<IndexerView["sit_out"]>;

/** The host (and port) of a connection's URL; a URL that does not parse is returned as is. */
export function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

/** Whether the indexer or download client is slskd, which Sources lists on its own. */
export function isSoulseek(connection: { readonly kind: string }): boolean {
  return connection.kind === SOULSEEK;
}

/** Whether the connection's last check found it broken. */
export function isUnhealthy(connection: { readonly health?: string | null }): boolean {
  return connection.health === UNHEALTHY;
}

/** Whether the indexer is enabled and benched: sitting out a run of timeouts. */
export function isBenched(indexer: Pick<IndexerView, "enabled" | "sit_out">): boolean {
  return indexer.enabled && indexer.sit_out?.cause === "timed_out";
}
/**
 * An indexer's one useful number: its imports and its search time ("186 imported ·
 * about 24 s a search"), or, with nothing imported, when it was last searched.
 */
export function indexerUsage(indexer: IndexerView, nowMs: number = Date.now()): string {
  if (indexer.imported_count > 0) {
    const imported = `${formatCount(indexer.imported_count)} imported`;
    if (indexer.avg_search_ms === null) {
      return imported;
    }
    const secs = Math.max(1, Math.round(indexer.avg_search_ms / MS_PER_SECOND));
    return `${imported} · about ${secs} s a search`;
  }
  return indexer.last_search_at === null
    ? "Not searched yet"
    : `Last search ${lowerFirst(formatAgo(indexer.last_search_at, nowMs))}`;
}

/** The phone's shorter line: "186 imported", or "searched 12 min ago". */
export function indexerPhoneUsage(indexer: IndexerView, nowMs: number = Date.now()): string {
  if (indexer.imported_count > 0) {
    return `${formatCount(indexer.imported_count)} imported`;
  }
  return indexer.last_search_at === null
    ? "not searched yet"
    : `searched ${lowerFirst(formatAgo(indexer.last_search_at, nowMs))}`;
}

/**
 * The fix an enabled indexer's row carries while it sits out: a test search for a
 * bench, a Test for a cause a probe clears; none while cider waits out a rate
 * limit or a bot challenge.
 */
export function indexerFix(
  indexer: Pick<IndexerView, "enabled" | "sit_out">,
): "test-search" | "test" | null {
  if (!indexer.enabled || indexer.sit_out === null) {
    return null;
  }
  switch (indexer.sit_out.cause) {
    case "timed_out":
      return "test-search";
    case "rate_limited":
    case "challenged":
      return null;
    case "auth_refused":
    case "unreachable":
    case "malformed":
    case "failed":
    case "blocked":
      return "test";
    default:
      return unreachable(
        indexer.sit_out.cause,
        `Unhandled source cause: ${JSON.stringify(indexer.sit_out.cause)}`,
      );
  }
}

type ProbeClearedCause = Exclude<SourceCauseView, "rate_limited" | "timed_out">;

/** What a source sitting out for a cause a probe clears does, said after its name. */
export const CAUSE_PHRASES = {
  challenged: "blocked by the site's bot protection",
  auth_refused: "refuses cider's login",
  unreachable: "can't be reached",
  malformed: "answers in a way cider can't read",
  failed: "failing",
  blocked: "address isn't allowed",
} as const satisfies Record<ProbeClearedCause, string>;

// `at` in Unix seconds, read against `nowMs`, epoch milliseconds.
interface Moment {
  readonly at: number;
  readonly nowMs?: number;
}

/** A time at its clock today ("17:20"), else with its day ("26 Nov 17:20"). */
export function atTime({ at, nowMs = Date.now() }: Moment): string {
  return isToday(at, nowMs) ? formatClock(at) : formatUnixDayTime(at, nowMs);
}

function sinceWhen({ at, nowMs = Date.now() }: Moment): string {
  return isToday(at, nowMs) ? formatClock(at) : formatUnixDayMonth(at, nowMs);
}

function slowedDown(until: Moment): string {
  return `slowed down by the site until ${atTime(until)}`;
}

/** Why a source sat out a release search: "slowed down by the site until 17:20". */
export function skippedReason(skipped: SkippedSourceView, nowMs: number = Date.now()): string {
  switch (skipped.cause) {
    case "rate_limited":
      return slowedDown({ at: skipped.until, nowMs });
    case "timed_out":
      return `benched until ${atTime({ at: skipped.until, nowMs })}`;
    case "challenged":
    case "auth_refused":
    case "unreachable":
    case "malformed":
    case "failed":
    case "blocked":
      return CAUSE_PHRASES[skipped.cause];
    default:
      return unreachable(skipped.cause, `Unhandled source cause: ${JSON.stringify(skipped.cause)}`);
  }
}

/**
 * A sitting-out indexer's state line: since when and what readmits it ("Since 14:05 ·
 * cider checks it again at 14:20"), or, slowed down, until when.
 */
export function sitOutLine(
  indexer: Pick<IndexerView, "auth_kind" | "imported_count">,
  sitOut: SitOut,
  nowMs: number = Date.now(),
): string {
  const since = `Since ${sinceWhen({ at: sitOut.since, nowMs })}`;
  const next = atTime({ at: sitOut.until, nowMs });
  switch (sitOut.cause) {
    case "rate_limited":
      return upperFirst(slowedDown({ at: sitOut.until, nowMs }));
    case "timed_out":
      return `${since} · ${formatCount(indexer.imported_count)} imported`;
    case "auth_refused":
      return indexer.auth_kind === FORM_LOGIN
        ? `${since} · cider tries its login again at ${next}`
        : `${since} · cider checks it again at ${next}`;
    case "challenged":
    case "unreachable":
    case "malformed":
    case "failed":
      return `${since} · cider checks it again at ${next}`;
    case "blocked":
      return `${since} · fix its URL or turn on Allow local-network addresses in Settings › Network`;
    default:
      return unreachable(sitOut.cause, `Unhandled source cause: ${JSON.stringify(sitOut.cause)}`);
  }
}

interface SitOutReason {
  readonly text: string;
  readonly tone: ReasonTone;
}

/**
 * Why a sitting-out indexer sits out: a bench's run of timeouts and what readmits it,
 * a parked source's bot protection (no failure), else its run's reason; none
 * while slowed down.
 */
export function sitOutReason(sitOut: SitOut, nowMs: number = Date.now()): SitOutReason | null {
  switch (sitOut.cause) {
    case "rate_limited":
      return null;
    case "timed_out": {
      const timeouts = formatCountOf(sitOut.timeouts_in_a_row, {
        one: "timeout",
        many: "timeouts",
      });
      const next = atTime({ at: sitOut.until, nowMs });
      return {
        text: `Benched after ${timeouts} in a row; cider searches it again at ${next}, or a test search readmits it now`,
        tone: "failed",
      };
    }
    case "challenged":
      return {
        text: `${upperFirst(CAUSE_PHRASES.challenged)}; cider never works around it`,
        tone: "off",
      };
    case "auth_refused":
    case "unreachable":
    case "malformed":
    case "failed":
    case "blocked":
      return { text: sitOut.detail, tone: "failed" };
    default:
      return unreachable(sitOut.cause, `Unhandled source cause: ${JSON.stringify(sitOut.cause)}`);
  }
}

/**
 * How the settings index names a sitting-out indexer: a fact for one slowed down or
 * parked ("The Pirate Bay slowed down by the site until 17:20"), else the word its
 * red lead says ("benched" or "failing").
 */
export function sitOutStanding(
  name: string,
  sitOut: SitOut,
  nowMs: number = Date.now(),
): { readonly fact: string } | { readonly lead: "benched" | "failing" } {
  switch (sitOut.cause) {
    case "rate_limited":
      return { fact: `${name} ${slowedDown({ at: sitOut.until, nowMs })}` };
    case "challenged":
      return { fact: `${name} parked: ${CAUSE_PHRASES.challenged}` };
    case "timed_out":
      return { lead: "benched" };
    case "auth_refused":
    case "unreachable":
    case "malformed":
    case "failed":
    case "blocked":
      return { lead: "failing" };
    default:
      return unreachable(sitOut.cause, `Unhandled source cause: ${JSON.stringify(sitOut.cause)}`);
  }
}

/** Since when an enabled download client does not answer ("since 07:56"), or `null` while it does. */
export function clientSince(
  client: Pick<DownloadClientView, "enabled" | "unread_since">,
  nowMs: number = Date.now(),
): string | null {
  return client.enabled && client.unread_since !== null
    ? `since ${atTime({ at: client.unread_since, nowMs })}`
    : null;
}

/** What a download client's line says after its host: its path mappings, and since when it is silent. */
export function clientFacts(client: DownloadClientView, nowMs: number = Date.now()): string[] {
  const mappings = client.path_mappings.length;
  return [
    mappings > 0 ? formatCountOf(mappings, { one: "path mapping", many: "path mappings" }) : null,
    clientSince(client, nowMs),
  ].filter((part) => part !== null);
}

/** A download-client protocol and the clients that speak it, in the Add client menu's order. */
export interface ClientProtocol {
  readonly label: string;
  readonly clients: readonly { readonly kind: DownloadClientKind; readonly name: string }[];
}

export const CLIENT_PROTOCOLS: readonly ClientProtocol[] = [
  { label: "Torrent", clients: [{ kind: "qbittorrent", name: "qBittorrent" }] },
  {
    label: "Usenet",
    clients: [
      { kind: "sabnzbd", name: "SABnzbd" },
      { kind: "nzbget", name: "NZBGet" },
    ],
  },
  { label: "Soulseek", clients: [{ kind: "soulseek", name: "slskd" }] },
];
