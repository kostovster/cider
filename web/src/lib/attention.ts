import type { AttentionView, HomeView, MissingSetting, SittingOutSourceView } from "@/lib/api";
import { CAUSE_PHRASES, atTime } from "@/lib/connections";
import { dotJoin, formatCount, formatCountOf, formatList } from "@/lib/format";
import { MEDIA } from "@/lib/libraryMedia";
import { downloadsPath, SCAN_REVIEW_PATH } from "@/lib/pages";
import { settingsHref } from "@/lib/settingsSections";
import { factChip, type ChipStatus } from "@/lib/status/chip";
import { hardlinkChip, NOT_ANSWERING, rootStateChip, sitOutChip } from "@/lib/status/connections";
import { listPath } from "@/lib/titlePath";
import { unreachable } from "@/lib/utils";

/** A condition Home shows: one field of the served `attention`. */
export type AttentionKind = keyof AttentionView;

/** One row of Home's Needs you panel. */
export interface AttentionItem {
  readonly kind: AttentionKind;
  readonly key: string;
  readonly to: string;
  readonly title: string;
  /** The coloured word that leads the row's second line, when the condition has a state. */
  readonly status: ChipStatus | null;
  /** The rest of the second line, muted; empty when the status says it all. */
  readonly detail: string;
  readonly action: string;
  /** The short name the phone's one Needs you row lists it by ("RuTracker login"). */
  readonly summary: string;
  /** The scanning root folder's progress, 0 to 1. */
  readonly progress?: number;
}

/** One backlog line of Home's Library panel: a link with no colour. */
export interface LibraryLine {
  readonly kind: AttentionKind;
  readonly to: string;
  readonly lead: string;
  readonly detail: string;
}

/** Broken first, then decisions, then backlog. */
export const ATTENTION_ORDER = [
  "clients_not_answering",
  "root_folders_unusable",
  "setup_gaps",
  "scan_waiting",
  "source_sitting_out",
  "subtitles_not_answering",
  "review_pending",
  "grabs_stuck",
  "hardlinks_unavailable",
  "movies_missing",
  "albums_missing",
  "titles_got_nothing",
] as const satisfies readonly AttentionKind[];

/** Where the TMDB key and the MusicBrainz contact are set, both fields open. */
export const SETTING_ROUTE = settingsHref("plex", "metadata");

/** Where each condition's action leads; a setup gap's is its own. */
export const ATTENTION_ROUTES = {
  clients_not_answering: settingsHref("downloading", "download-clients"),
  root_folders_unusable: settingsHref("library", "root-folders"),
  scan_waiting: SETTING_ROUTE,
  source_sitting_out: settingsHref("sources", "indexers"),
  subtitles_not_answering: settingsHref("library", "subtitles"),
  review_pending: SCAN_REVIEW_PATH,
  grabs_stuck: downloadsPath({ part: "downloading" }),
  hardlinks_unavailable: settingsHref("library", "root-folders"),
  movies_missing: listPath("movie", "missing"),
  albums_missing: listPath("artist", "missing"),
  titles_got_nothing: downloadsPath({ part: "history", filter: "failed" }),
} as const satisfies Record<Exclude<AttentionKind, "setup_gaps">, string>;

/** How a sentence names a setting the scan waits for, and the action that supplies it. */
export const SETTING_NAMES = {
  tmdb_api_key: { phrase: "a TMDB API key", action: "Add TMDB key" },
  musicbrainz_user_agent: {
    phrase: "a MusicBrainz contact email",
    action: "Add MusicBrainz email",
  },
} as const satisfies Record<MissingSetting, { phrase: string; action: string }>;

function clientsNotAnswering(clients: AttentionView["clients_not_answering"]): AttentionItem[] {
  return clients.map((client) => ({
    kind: "clients_not_answering",
    key: `clients_not_answering:${client.client_id}`,
    to: ATTENTION_ROUTES.clients_not_answering,
    title: client.name,
    status: NOT_ANSWERING,
    detail: `since ${atTime({ at: client.since })}`,
    action: "Open",
    summary: `${client.name} not answering`,
  }));
}

function rootFoldersUnusable(folders: AttentionView["root_folders_unusable"]): AttentionItem[] {
  return folders.map((folder) => {
    const name = `${MEDIA[folder.media_type].label} folder`;
    return {
      kind: "root_folders_unusable",
      key: `root_folders_unusable:${folder.root_folder_id}`,
      to: ATTENTION_ROUTES.root_folders_unusable,
      title: folder.path,
      status: rootStateChip(folder.state),
      detail: name,
      action: "Open",
      summary: name,
    };
  });
}

const SETUP_GAPS = {
  root_folder: {
    to: settingsHref("library", "root-folders"),
    title: "No library folder",
    detail: "cider has nowhere to put files",
    action: "Add",
    summary: "library folder",
  },
  tmdb_api_key: {
    to: SETTING_ROUTE,
    title: "No TMDB key",
    detail: "Movies and series are off",
    action: SETTING_NAMES.tmdb_api_key.action,
    summary: "TMDB key",
  },
  musicbrainz_user_agent: {
    to: SETTING_ROUTE,
    title: "No MusicBrainz email",
    detail: "Music is off",
    action: SETTING_NAMES.musicbrainz_user_agent.action,
    summary: "MusicBrainz email",
  },
  download_client: {
    to: settingsHref("downloading", "download-clients"),
    title: "No download client",
    detail: "Nothing can be downloaded",
    action: "Add",
    summary: "download client",
  },
  indexer: {
    to: settingsHref("sources", "indexers"),
    title: "No indexer",
    detail: "Nothing can be found",
    action: "Add",
    summary: "indexer",
  },
} as const satisfies Record<
  AttentionView["setup_gaps"][number],
  Pick<AttentionItem, "to" | "title" | "detail" | "action" | "summary">
>;

function setupGaps(gaps: AttentionView["setup_gaps"]): AttentionItem[] {
  return gaps.map((gap) => ({
    kind: "setup_gaps",
    key: `setup_gaps:${gap}`,
    status: null,
    ...SETUP_GAPS[gap],
  }));
}

function scanWaiting(scan: AttentionView["scan_waiting"]): AttentionItem[] {
  const first = scan?.waiting_for[0];
  if (!scan || first === undefined) {
    return [];
  }
  const title = `Library scan is waiting for ${scan.waiting_for
    .map((setting) => SETTING_NAMES[setting].phrase)
    .join(" and ")}`;
  const scanning = scan.roots.find((root) => root.walk.phase === "scanning");
  const total = scanning?.total ?? null;
  const parts: string[] = [];
  if (scanning && total !== null) {
    const media = MEDIA[scanning.media_type].label;
    parts.push(
      `${media} is scanning, ${formatCount(scanning.done)} of ${formatCountOf(total, { one: "folder", many: "folders" })}`,
    );
  }
  if (scan.sent_to_review > 0) {
    parts.push(`${formatCount(scan.sent_to_review)} sent to review so far`);
  }
  const item: AttentionItem = {
    kind: "scan_waiting",
    key: "scan_waiting",
    to: ATTENTION_ROUTES.scan_waiting,
    title,
    status: null,
    detail: parts.length > 0 ? parts.join(" · ") : "It goes on once that is set",
    action: SETTING_NAMES[first].action,
    summary: "library scan",
  };
  return scanning && total !== null && total > 0
    ? [{ ...item, progress: Math.min(1, scanning.done / total) }]
    : [item];
}

const SUMMARY_WORDS = {
  timed_out: "benched",
  auth_refused: "login",
  unreachable: "unreachable",
  malformed: "unreadable",
  failed: CAUSE_PHRASES.failed,
  blocked: "address",
} as const satisfies Record<
  Exclude<SittingOutSourceView["cause"], "rate_limited" | "challenged">,
  string
>;

function sourceRow(source: SittingOutSourceView): AttentionItem {
  const row = {
    kind: "source_sitting_out",
    key: `source_sitting_out:${source.indexer_id}`,
    to: ATTENTION_ROUTES.source_sitting_out,
    title: source.name,
    status: sitOutChip(source.cause),
    action: "Open",
  } as const;
  switch (source.cause) {
    case "timed_out":
      return {
        ...row,
        detail: `${formatCountOf(source.timeouts_in_a_row, { one: "timeout", many: "timeouts" })} in a row`,
        summary: `${source.name} ${SUMMARY_WORDS.timed_out}`,
      };
    case "blocked":
      return {
        ...row,
        detail: "fix its URL",
        summary: `${source.name} ${SUMMARY_WORDS.blocked}`,
      };
    case "auth_refused":
    case "unreachable":
    case "malformed":
    case "failed":
      return {
        ...row,
        detail: `since ${atTime({ at: source.since })}`,
        summary: `${source.name} ${SUMMARY_WORDS[source.cause]}`,
      };
    case "rate_limited":
    case "challenged":
      throw new Error("Home is never served a source a rate limit slows down or a bot parks");
    default:
      return unreachable(source.cause, `unknown source cause: ${JSON.stringify(source.cause)}`);
  }
}

function sourceSittingOut(sources: AttentionView["source_sitting_out"]): AttentionItem[] {
  return sources.map(sourceRow);
}

function subtitlesNotAnswering(silent: AttentionView["subtitles_not_answering"]): AttentionItem[] {
  return silent === null
    ? []
    : [
        {
          kind: "subtitles_not_answering",
          key: "subtitles_not_answering",
          to: ATTENTION_ROUTES.subtitles_not_answering,
          title: "Subtitles",
          status: NOT_ANSWERING,
          detail: `since ${atTime({ at: silent.since })}`,
          action: "Open",
          summary: "subtitles",
        },
      ];
}

function reviewPending(review: AttentionView["review_pending"]): AttentionItem[] {
  if (!review) {
    return [];
  }
  const title = `${formatCountOf(review.count, { one: "folder needs", many: "folders need" })} a match`;
  const earlier = review.count - review.this_scan;
  const split =
    earlier > 0
      ? `${formatCount(earlier)} from earlier scans · ${formatCount(review.this_scan)} from this one`
      : "All from this scan";
  const first = review.labels[0] ?? "";
  const more = review.count > 1 ? ` and ${formatCount(review.count - 1)} more` : "";
  return [
    {
      kind: "review_pending",
      key: "review_pending",
      to: ATTENTION_ROUTES.review_pending,
      title,
      status: null,
      detail: review.this_scan > 0 ? split : `${first}${more}`,
      action: "Review",
      summary: formatCountOf(review.count, { one: "folder", many: "folders" }),
    },
  ];
}

function grabsStuck(stuck: AttentionView["grabs_stuck"]): AttentionItem[] {
  if (!stuck) {
    return [];
  }
  const albums =
    stuck.kinds.length === stuck.count && stuck.kinds.every((kind) => kind === "album");
  const grabs = albums
    ? formatCountOf(stuck.count, { one: "album grab", many: "album grabs" })
    : formatCountOf(stuck.count, { one: "grab", many: "grabs" });
  return [
    {
      kind: "grabs_stuck",
      key: "grabs_stuck",
      to: ATTENTION_ROUTES.grabs_stuck,
      title: `${grabs} stuck`,
      status: factChip(
        "missing",
        stuck.never_moved ? "No progress since grabbed" : "No progress in 3 days",
      ),
      detail: formatList(stuck.clients),
      action: "View",
      summary: formatCountOf(stuck.count, { one: "stuck grab", many: "stuck grabs" }),
    },
  ];
}

function hardlinksUnavailable(roots: AttentionView["hardlinks_unavailable"]): AttentionItem[] {
  if (roots.length === 0) {
    return [];
  }
  const count = formatCountOf(roots.length, { one: "root", many: "roots" });
  return [
    {
      kind: "hardlinks_unavailable",
      key: "hardlinks_unavailable",
      to: ATTENTION_ROUTES.hardlinks_unavailable,
      title: "Hardlinks unavailable",
      status: hardlinkChip("copies"),
      detail: count,
      action: "Open",
      summary: `${count} copying`,
    },
  ];
}

const KEEPS_SEARCHING = "cider keeps searching";

function moviesWanted(missing: AttentionView["movies_missing"]): LibraryLine | null {
  if (!missing) {
    return null;
  }
  const { in_cinemas: inCinemas, waiting_for_release: notOut } = missing;
  return {
    kind: "movies_missing",
    to: ATTENTION_ROUTES.movies_missing,
    lead: `${formatCountOf(missing.count, { one: "movie", many: "movies" })} wanted`,
    detail:
      dotJoin([
        inCinemas > 0 ? `${formatCount(inCinemas)} in cinemas` : null,
        notOut > 0 ? `${formatCount(notOut)} not out yet` : null,
      ]) || KEEPS_SEARCHING,
  };
}

function albumsMissing(missing: AttentionView["albums_missing"]): LibraryLine | null {
  if (!missing) {
    return null;
  }
  return {
    kind: "albums_missing",
    to: ATTENTION_ROUTES.albums_missing,
    lead: `${formatCountOf(missing.count, { one: "album", many: "albums" })} missing tracks`,
    detail: KEEPS_SEARCHING,
  };
}

/** How many titles got nothing: "37 titles got nothing". */
export function gotNothingText(count: number): string {
  return `${formatCountOf(count, { one: "title", many: "titles" })} got nothing`;
}

function titlesGotNothing(titles: AttentionView["titles_got_nothing"]): LibraryLine | null {
  if (!titles) {
    return null;
  }
  return {
    kind: "titles_got_nothing",
    to: ATTENTION_ROUTES.titles_got_nothing,
    lead: gotNothingText(titles.count),
    detail: "Last 30 days",
  };
}

// Needs you holds what the operator acts on; the Library panel the backlog cider
// works through by itself.
type Condition<V> =
  | { readonly place: "needs_you"; readonly rows: (value: V) => AttentionItem[] }
  | { readonly place: "library"; readonly line: (value: V) => LibraryLine | null };

const CONDITIONS: { readonly [K in AttentionKind]: Condition<AttentionView[K]> } = {
  clients_not_answering: { place: "needs_you", rows: clientsNotAnswering },
  root_folders_unusable: { place: "needs_you", rows: rootFoldersUnusable },
  setup_gaps: { place: "needs_you", rows: setupGaps },
  scan_waiting: { place: "needs_you", rows: scanWaiting },
  source_sitting_out: { place: "needs_you", rows: sourceSittingOut },
  subtitles_not_answering: { place: "needs_you", rows: subtitlesNotAnswering },
  review_pending: { place: "needs_you", rows: reviewPending },
  grabs_stuck: { place: "needs_you", rows: grabsStuck },
  hardlinks_unavailable: { place: "needs_you", rows: hardlinksUnavailable },
  movies_missing: { place: "library", line: moviesWanted },
  albums_missing: { place: "library", line: albumsMissing },
  titles_got_nothing: { place: "library", line: titlesGotNothing },
};

function rowsOf<K extends AttentionKind>(
  kind: K,
  attention: Pick<AttentionView, K>,
): AttentionItem[] {
  const condition: Condition<AttentionView[K]> = CONDITIONS[kind];
  return condition.place === "needs_you" ? condition.rows(attention[kind]) : [];
}

function lineOf<K extends AttentionKind>(
  kind: K,
  attention: Pick<AttentionView, K>,
): LibraryLine[] {
  const condition: Condition<AttentionView[K]> = CONDITIONS[kind];
  const line = condition.place === "library" ? condition.line(attention[kind]) : null;
  return line ? [line] : [];
}

/** Needs you's rows in {@link ATTENTION_ORDER}: one per condition the operator acts on (one per listed client, root folder, setup gap and source). */
export function needsYou(home: HomeView): AttentionItem[] {
  return ATTENTION_ORDER.flatMap((kind) => rowsOf(kind, home.attention));
}

/** The Library panel's backlog lines in {@link ATTENTION_ORDER}, one per condition that holds. */
export function libraryLines(home: HomeView): LibraryLine[] {
  return ATTENTION_ORDER.flatMap((kind) => lineOf(kind, home.attention));
}

/** The Settings item's red dot: what fails ("1 source failing"), or `null` while nothing does. */
export function settingsHealth(home: HomeView): string | null {
  const { failing_sources: sources, failing_clients: clients } = home.settings_health;
  if (sources + clients === 0) {
    return null;
  }
  return [
    sources > 0 ? `${formatCountOf(sources, { one: "source", many: "sources" })} failing` : "",
    clients > 0
      ? `${formatCountOf(clients, { one: "download client", many: "download clients" })} failing`
      : "",
  ]
    .filter((part) => part !== "")
    .join(", ");
}

/** A settings section that needs the operator: something failing, or something to look at. */
export type SectionHealth = "failed" | "missing";

/** The settings sections Home's read says need the operator, by section id. */
export function sectionHealth(home: HomeView): {
  readonly sources?: SectionHealth;
  readonly downloading?: SectionHealth;
  readonly library?: SectionHealth;
} {
  const { failing_sources: sources, failing_clients: clients } = home.settings_health;
  const { root_folders_unusable: unusable, hardlinks_unavailable: copying } = home.attention;
  return {
    ...(sources > 0 ? { sources: "failed" } : {}),
    ...(clients > 0 ? { downloading: "failed" } : {}),
    ...(unusable.length > 0
      ? { library: "failed" }
      : copying.length > 0
        ? { library: "missing" }
        : {}),
  };
}
