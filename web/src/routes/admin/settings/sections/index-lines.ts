import type {
  AttentionView,
  DownloadClientView,
  IndexerView,
  JellyfinSettingsView,
  MetadataSettingsView,
  PlexSettingsView,
  RootFolderView,
  UserView,
} from "@/lib/api";
import { isHousehold } from "@/lib/accounts";
import { isUnhealthy, sitOutStanding } from "@/lib/connections";
import { formatBytes, formatCount, formatCountOf, formatList } from "@/lib/format";
import { factChip, type ChipStatus } from "@/lib/status";

/** A section's health line: what needs the operator first, in its status colour, then the facts. */
export interface HealthLine {
  readonly lead?: ChipStatus;
  readonly facts: readonly string[];
}

/** The line a section's index row shows from `lg`, and the shorter one below it. */
export interface SectionLines {
  readonly desktop: HealthLine;
  readonly phone: HealthLine;
}

const HEALTHY = "healthy";

function both(line: HealthLine): SectionLines {
  return { desktop: line, phone: line };
}

function present(...facts: readonly (string | false)[]): string[] {
  return facts.filter((fact): fact is string => fact !== false);
}

/**
 * Sources: the failing indexers by name, then how many answer and each one its site
 * slows down or that is parked.
 */
export function sourcesLines(
  indexers: readonly IndexerView[],
  nowMs: number = Date.now(),
): SectionLines {
  const enabled = indexers.filter((indexer) => indexer.enabled);
  if (enabled.length === 0) {
    return both({ lead: factChip("missing", "No indexer enabled"), facts: [] });
  }
  const healthy = enabled.filter(
    (indexer) => indexer.health === HEALTHY && indexer.sit_out === null,
  ).length;
  const standings = enabled.flatMap((indexer) =>
    indexer.sit_out === null
      ? []
      : [{ name: indexer.name, ...sitOutStanding(indexer.name, indexer.sit_out, nowMs) }],
  );
  const facts = [
    ...present(healthy > 0 && `${formatCount(healthy)} healthy`),
    ...standings.flatMap((standing) => ("fact" in standing ? [standing.fact] : [])),
  ];
  const failing = standings.flatMap((standing) => ("lead" in standing ? [standing] : []));
  if (failing.length === 0) {
    return both({ facts });
  }
  const state = failing.every((source) => source.lead === "benched") ? "benched" : "failing";
  const lead = factChip("failed", `${formatList(failing.map((source) => source.name))} ${state}`);
  return both({ lead, facts });
}

/** Downloading: the clients and how they answer, then the blocked releases. */
export function downloadingLines({
  clients,
  blocked,
}: {
  clients: readonly DownloadClientView[];
  blocked: number;
}): SectionLines {
  const enabled = clients.filter((client) => client.enabled);
  if (enabled.length === 0) {
    return both({ lead: factChip("missing", "No download client enabled"), facts: [] });
  }
  const failing = enabled.filter(isUnhealthy);
  const healthy = enabled.filter((client) => client.health === HEALTHY);
  const lead =
    failing.length === 0
      ? undefined
      : factChip("failed", `${formatList(failing.map((client) => client.name))} failing`);
  const withLead = (facts: string[]): HealthLine => (lead ? { lead, facts } : { facts });
  return {
    desktop: withLead(
      present(
        healthy.length > 0 && `${formatList(healthy.map((client) => client.name))} healthy`,
        blocked > 0 && `${formatCount(blocked)} blocked ${blocked === 1 ? "release" : "releases"}`,
      ),
    ),
    phone: withLead(
      present(
        healthy.length > 0 &&
          `${formatCountOf(healthy.length, { one: "client", many: "clients" })} healthy`,
        blocked > 0 && `${formatCount(blocked)} blocked`,
      ),
    ),
  };
}

/** Library: the listed roots imports copy into, then the free space. */
export function libraryLines({
  unavailable,
  roots,
  freeBytes,
}: {
  unavailable: AttentionView["hardlinks_unavailable"];
  roots: readonly RootFolderView[];
  freeBytes: number;
}): SectionLines {
  if (roots.length === 0) {
    return both({ lead: factChip("missing", "No root folder"), facts: [] });
  }
  const free = `${formatBytes(freeBytes)} free`;
  const copyingIds = new Set(unavailable.map((root) => root.root_folder_id));
  const copying = roots.filter((root) => copyingIds.has(root.id)).length;
  if (copying === 0) {
    const folders = formatCountOf(roots.length, { one: "root folder", many: "root folders" });
    return { desktop: { facts: [folders, free] }, phone: { facts: [folders] } };
  }
  const hardlinks = "Hardlinks unavailable on";
  return {
    desktop: {
      lead: factChip(
        "missing",
        `${hardlinks} ${formatCount(copying)} of ${formatCountOf(roots.length, { one: "root", many: "roots" })}`,
      ),
      facts: [free],
    },
    phone: {
      lead: factChip(
        "missing",
        `${hardlinks} ${formatCountOf(copying, { one: "root", many: "roots" })}`,
      ),
      facts: [],
    },
  };
}

/** Media servers: the servers set up, then the metadata sources. */
export function mediaServerLines({
  plex,
  jellyfin,
  metadata,
}: {
  plex: PlexSettingsView;
  jellyfin: JellyfinSettingsView;
  metadata: MetadataSettingsView;
}): SectionLines {
  const servers = present(
    Boolean(plex.url && plex.has_token) && "Plex",
    Boolean(jellyfin.url && jellyfin.has_api_key) && "Jellyfin",
  );
  const sources = present(
    metadata.has_tmdb_api_key && "TMDB",
    Boolean(metadata.musicbrainz_user_agent) && "MusicBrainz",
  );
  const connected = servers.length > 0 ? `${formatList(servers)} connected` : "No media server";
  return both(
    sources.length > 0
      ? { facts: [connected, formatList(sources)] }
      : { lead: factChip("missing", "No metadata source"), facts: [connected] },
  );
}

/** Quality: the profile counts. */
export function qualityLines({
  qualityProfiles,
  metadataProfiles,
}: {
  qualityProfiles: number;
  metadataProfiles: number;
}): SectionLines {
  const quality = formatCountOf(qualityProfiles, { one: "profile", many: "profiles" });
  const metadata = formatCountOf(metadataProfiles, { one: "album type", many: "album types" });
  return { desktop: { facts: [quality, metadata] }, phone: { facts: [quality] } };
}

/** Access: the accounts, then the household members whose requests skip approval. */
export function accessLines(users: readonly UserView[]): SectionLines {
  const autoApprove = users.filter((user) => isHousehold(user) && user.auto_approve).length;
  return both({
    facts: present(
      formatCountOf(users.length, { one: "user", many: "users" }),
      autoApprove > 0 && `${formatCount(autoApprove)} on auto-approve`,
    ),
  });
}

/** Network: whether local-network addresses are allowed. */
export function networkLines(allowPrivate: boolean): SectionLines {
  return both({ facts: [`Local-network addresses ${allowPrivate ? "allowed" : "blocked"}`] });
}
