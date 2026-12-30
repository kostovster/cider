import { http, HttpResponse, type JsonBodyType, type RequestHandler } from "msw";

import type {
  ApplyCutoffView,
  BlocklistEntryView,
  DownloadClientView,
  DownloadSettingsView,
  HomeView,
  IndexerView,
  LibraryMediaView,
  MetadataProfileView,
  MetadataSettingsView,
  PlexSettingsView,
  QualityProfileView,
  ReconcileSettingsView,
  RootFolderView,
  SecurityStatusView,
  SessionView,
  SubscriberView,
  UserView,
  WebhooksSettingsView,
} from "@/lib/api";
import { isSoulseek } from "@/lib/connections";
import {
  EMPTY_ROOT_FOLDER,
  NO_INDEXER_USE,
  makeHomeView,
  makeJellyfinSettings,
  makeSubtitleSettings,
} from "@/test/fixtures";
import { HOME_MOCKUP_ATTENTION } from "@/test/mockups/home";
import { METADATA_PROFILES_MOCKUP, QUALITY_PROFILES_MOCKUP } from "@/test/quality-servers";

/** Everything the settings pages read. */
export interface SettingsMockup {
  readonly home: HomeView;
  readonly indexers: IndexerView[];
  readonly clients: DownloadClientView[];
  readonly blocklist: BlocklistEntryView[];
  readonly downloadSettings: DownloadSettingsView;
  readonly reconcileSettings: ReconcileSettingsView;
  readonly cutoffPreview: ApplyCutoffView;
  readonly roots: RootFolderView[];
  readonly plex: PlexSettingsView;
  readonly metadata: MetadataSettingsView;
  readonly qualityProfiles: QualityProfileView[];
  readonly metadataProfiles: MetadataProfileView[];
  readonly users: UserView[];
  readonly webhooks: WebhooksSettingsView;
  readonly subscribers: SubscriberView[];
  readonly security: SecurityStatusView;
  readonly version: string;
  readonly sessions: SessionView[];
}

const ADDED = 1_762_000_000;
const DAY_SECS = 86_400;
const SESSION_DAYS = 30;

/** A username long enough to wrap or truncate wherever it shows. */
export const LONG_USERNAME = "household-owner-with-a-long-name@family-media.example.org";

const SAFARI_IPHONE =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";
const CHROME_LINUX =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const SAFARI_MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15";

function indexer(
  id: number,
  name: string,
  kind: string,
  health: Exclude<IndexerView["health"], undefined>,
  use: Partial<IndexerView> = {},
): IndexerView {
  return {
    ...NO_INDEXER_USE,
    id,
    name,
    kind,
    url: `https://${kind}.example`,
    auth_kind: "none",
    categories: [],
    enabled: true,
    has_secret: false,
    priority: 25,
    created_at: ADDED,
    health,
    ...use,
  };
}

function client(
  id: number,
  name: string,
  kind: string,
  url: string,
  use: Partial<DownloadClientView> = {},
): DownloadClientView {
  return {
    id,
    name,
    kind,
    url,
    auth_kind: kind === "soulseek" ? "api_key" : "password",
    has_password: true,
    enabled: true,
    path_mappings: [],
    created_at: ADDED,
    health: "healthy",
    unread_since: null,
    indexer_id: null,
    ...use,
  };
}

function root(id: number, path: string, mediaType: LibraryMediaView): RootFolderView {
  return { ...EMPTY_ROOT_FOLDER, id, path, media_type: mediaType, created_at: ADDED };
}

function user(
  id: number,
  username: string,
  role: string,
  { autoApprove = false, keys = 0, service = false } = {},
): UserView {
  return {
    id,
    username,
    role,
    auto_approve: autoApprove,
    api_key_count: keys,
    service_account: service,
  };
}

function localTime(
  now: Date,
  { days, hour, minute }: { days: number; hour: number; minute: number },
): number {
  const at = new Date(now.getFullYear(), now.getMonth(), now.getDate() - days, hour, minute);
  return Math.floor(at.getTime() / 1000);
}

function session(
  handle: string,
  {
    userAgent,
    signedIn,
    lastSeen,
    current,
  }: { userAgent: string; signedIn: number; lastSeen: number; current: boolean },
): SessionView {
  return {
    handle,
    user_agent: userAgent,
    created_at: signedIn,
    last_seen_at: lastSeen,
    expires_at: signedIn + SESSION_DAYS * DAY_SECS,
    current,
  };
}

/** Three sessions: this device first, one used today, one nine days ago. */
export function makeSessionsMockup(now: Date): SessionView[] {
  const nowSecs = Math.floor(now.getTime() / 1000);
  const twoDaysAgo = localTime(now, { days: 2, hour: 20, minute: 3 });
  const nineDaysAgo = localTime(now, { days: 9, hour: 18, minute: 40 });
  return [
    session("a1b2c3d4e5f60718293a4b5c6d7e8f90", {
      userAgent: SAFARI_IPHONE,
      signedIn: nowSecs - 60,
      lastSeen: nowSecs,
      current: true,
    }),
    session("0f1e2d3c4b5a69788796a5b4c3d2e1f0", {
      userAgent: CHROME_LINUX,
      signedIn: twoDaysAgo,
      lastSeen: localTime(now, { days: 0, hour: 9, minute: 12 }),
      current: false,
    }),
    session("9a8b7c6d5e4f30211203f4e5d6c7b8a9", {
      userAgent: SAFARI_MAC,
      signedIn: nineDaysAgo,
      lastSeen: nineDaysAgo,
      current: false,
    }),
  ];
}

interface Blocked {
  readonly artist?: string;
  readonly target: string;
  readonly release: string;
  readonly daysAgo: number;
}

interface BlockedGroup {
  readonly reason: string;
  readonly kind: BlocklistEntryView["kind"];
  readonly indexer: string;
  readonly targetKind: "movie" | "series" | "album";
  readonly count: number;
  readonly drawn: readonly Blocked[];
}

const EXPIRY_DAYS = 14;
const FILLER_DAYS = { temporary: 13, matcher: 60, permanent: 60 } as const;

// Lens groups: the reasons the server writes, the counts and the drawn rows.
const BLOCKED_GROUPS: readonly BlockedGroup[] = [
  {
    reason: "7 of 18 files did not transfer: 7 rejected by the peer",
    kind: "temporary",
    indexer: "Soulseek",
    targetKind: "album",
    count: 102,
    drawn: [
      { artist: "DJ Cam", target: "Underground Vibes", release: "Underground Vibes", daysAgo: 1 },
      {
        artist: "Klute",
        target: "The Draft",
        release: "2013 The Draft (Web, Commercial Suicide, SUICIDECD014)",
        daysAgo: 1,
      },
      { target: "0% Anxiety", release: "0% Anxiety (2023)", daysAgo: 9 },
      {
        artist: "The Chameleon",
        target: "Links / Just Close Your Eyes",
        release: "GLR014_The_Chameleon-Links-Just_Close_Your_Eyes_and_Listen",
        daysAgo: 9,
      },
    ],
  },
  {
    reason: "stalled: no download progress within the stall TTL",
    kind: "temporary",
    indexer: "Soulseek",
    targetKind: "album",
    count: 61,
    drawn: [
      { target: "My Life at 33", release: "My Life At 33", daysAgo: 5 },
      {
        artist: "Furney",
        target: "Every Word",
        release: "[SDE385] Furney - Every Word [2025]",
        daysAgo: 10,
      },
      {
        artist: "High Contrast",
        target: "The Agony & The Ecstasy",
        release: "[NHS204DD] High Contrast - The Agony & The Ecstasy",
        daysAgo: 12,
      },
    ],
  },
  {
    reason: "download client reported an error: a file in the album batch failed to transfer",
    kind: "temporary",
    indexer: "Soulseek",
    targetKind: "album",
    count: 14,
    drawn: [
      { target: "Destroy and Rebuild", release: "2012 Destroy And Rebuild V1 (WEB)", daysAgo: 6 },
      {
        target: "Pfau",
        release: "von seiten der gemeinde - ep - 2020 - pfau [flac]",
        daysAgo: 11,
      },
    ],
  },
  {
    reason: "completed download matched no wanted episode in the library",
    kind: "permanent",
    indexer: "The Pirate Bay",
    targetKind: "series",
    count: 8,
    drawn: [
      {
        target: "The Diplomat",
        release: "The Diplomat US S04E04 1080p WEB H264-CAKES",
        daysAgo: 26,
      },
      {
        target: "The Diplomat",
        release: "The Diplomat US S04E08 1080p WEB h264-ETHEL",
        daysAgo: 26,
      },
      {
        target: "The Diplomat",
        release: "The Diplomat US S04E07 1080p WEB H264-CAKES",
        daysAgo: 26,
      },
    ],
  },
  {
    reason: "deleted by operator",
    kind: "permanent",
    indexer: "The Pirate Bay",
    targetKind: "movie",
    count: 8,
    drawn: [
      {
        target: "The Creator",
        release: "The.Creator.2023.1080p.WEB-DL.DDP5.1.H.264-FLUX",
        daysAgo: 44,
      },
      {
        target: "Corner Office",
        release: "Corner.Office.2023.1080p.WEB-DL.DDP5.1.H.264-FLUX",
        daysAgo: 51,
      },
    ],
  },
];

/** 193 blocked releases, most recently blocked first, as the server lists them. */
export function makeBlocklistMockup(now: Date): BlocklistEntryView[] {
  const nowSecs = Math.floor(now.getTime() / 1000);
  let id = 0;
  const entries = BLOCKED_GROUPS.flatMap((group) =>
    Array.from({ length: group.count }, (_, i): BlocklistEntryView => {
      id += 1;
      const drawn = group.drawn[i];
      const blockedAt = nowSecs - (drawn?.daysAgo ?? FILLER_DAYS[group.kind]) * DAY_SECS - i;
      const target = drawn?.target ?? `${group.indexer} title ${i + 1}`;
      return {
        id,
        release_id: `release-${id}`,
        title: drawn?.release ?? `${target} (release ${i + 1})`,
        reason: group.reason,
        blocklisted_at: blockedAt,
        kind: group.kind,
        expires_at: group.kind === "temporary" ? blockedAt + EXPIRY_DAYS * DAY_SECS : null,
        indexer: group.indexer,
        target_kind: group.targetKind,
        target_id: id,
        target_title: target,
        target_artist: group.targetKind === "album" ? (drawn?.artist ?? "Various Artists") : null,
      };
    }),
  );
  return entries.sort((a, b) => b.blocklisted_at - a.blocklisted_at);
}

/** The index: RuTracker benched, one root that copies, 193 blocked releases. */
export function makeSettingsMockup(now: Date): SettingsMockup {
  const nowSecs = Math.floor(now.getTime() / 1000);
  return {
    home: makeHomeView({
      attention: { ...HOME_MOCKUP_ATTENTION, source_sitting_out: [] },
      settings_health: { failing_sources: 1, failing_clients: 0 },
    }),
    indexers: [
      indexer(1, "RuTracker", "rutracker", "unhealthy", {
        last_error: "indexer timed out 3 searches in a row",
        imported_count: 5,
        sit_out: {
          cause: "timed_out",
          since: localTime(now, { days: 0, hour: 9, minute: 40 }),
          until: localTime(now, { days: 0, hour: 17, minute: 20 }),
          strikes: 1,
          detail: "indexer timed out 3 searches in a row",
          timeouts_in_a_row: 3,
        },
      }),
      indexer(2, "The Pirate Bay", "the_pirate_bay", "healthy", {
        imported_count: 186,
        avg_search_ms: 24_000,
        last_search_at: nowSecs - 3 * 60,
      }),
      indexer(3, "Internet Archive", "internet_archive", "healthy", {
        avg_search_ms: 1_800,
        last_search_at: nowSecs - 12 * 60,
      }),
      indexer(4, "slskd", "soulseek", "healthy", {
        url: "http://127.0.0.1:5030",
        auth_kind: "api_key",
        has_secret: true,
        imported_count: 942,
        last_search_at: nowSecs - 3 * 60,
        download_client_id: 2,
      }),
    ],
    clients: [
      client(1, "qBittorrent", "qbittorrent", "http://localhost:8082", {
        auth_kind: "subnet",
        has_password: false,
        path_mappings: [{ remote: "/downloads", local: "/library/downloads" }],
      }),
      client(2, "slskd", "soulseek", "http://127.0.0.1:5030", {
        downloads_dir: "/library/soulseek",
        indexer_id: 4,
      }),
    ],
    blocklist: makeBlocklistMockup(now),
    downloadSettings: { unmonitor_at_cutoff: true, updated_at: ADDED },
    reconcileSettings: {
      reconcile_enabled: true,
      reconcile_interval_secs: 60,
      orphan_sweep_interval_secs: 3600,
      orphan_tmp_min_age_secs: 3600,
      removal_grace_secs: 300,
      soulseek_removal_grace_secs: 600,
      stall_ttl_secs: 7200,
      remove_failed_from_client: true,
      updated_at: ADDED,
    },
    cutoffPreview: { movies: 5, episodes: 9, seasons: 0, albums: 212, sweep_id: null },
    roots: [
      root(1, "/data/movies", "movies"),
      root(2, "/data/tv", "tv"),
      root(3, "/music", "music"),
    ],
    plex: { url: "http://127.0.0.1:32400", has_token: true, genres_and_covers: false },
    metadata: {
      has_tmdb_api_key: true,
      musicbrainz_user_agent: "cider (owner@example.com)",
      tmdb_region: "US",
    },
    qualityProfiles: [...QUALITY_PROFILES_MOCKUP],
    metadataProfiles: [...METADATA_PROFILES_MOCKUP],
    users: [
      user(1, "owner", "admin"),
      user(2, "apikey-admin", "admin", { keys: 1, service: true }),
      user(3, "alex", "user", { autoApprove: true }),
      user(4, "sam", "user", { autoApprove: true }),
      user(5, "kim", "user", { autoApprove: true }),
    ],
    webhooks: {
      allow_private: true,
      import_poll_secs: 10,
      rss_sync_secs: 1800,
      rss_min_recheck_secs: 7200,
      episode_sync_horizon_secs: 172_800,
      workers: 8,
    },
    subscribers: [
      {
        id: 1,
        name: "enhance-album",
        url: "http://10.0.4.80:7982/hooks/cider",
        event_filter: "album.imported",
        enabled: true,
        has_bearer: true,
        created_at: ADDED,
      },
    ],
    security: { api_key_pepper: { present: true, source: "loaded" } },
    version: "0.48.2",
    sessions: makeSessionsMockup(now),
  };
}

/** The mockup before its slskd was added: neither the source nor the download client. */
export function withoutSlskd(mockup: SettingsMockup): SettingsMockup {
  return {
    ...mockup,
    indexers: mockup.indexers.filter((indexer) => !isSoulseek(indexer)),
    clients: mockup.clients.filter((client) => !isSoulseek(client)),
  };
}

const json = (body: JsonBodyType) => () => HttpResponse.json(body);

/**
 * Answers every read the settings pages make, but `/api/me` and `/ws`, and the dry
 * run of applying the cutoff.
 */
export function settingsHandlers(mockup: SettingsMockup): RequestHandler[] {
  return [
    http.get("/api/home", json(mockup.home)),
    http.get("/api/indexers", json(mockup.indexers)),
    http.get("/api/download-clients", json(mockup.clients)),
    http.get("/api/blocklist", json(mockup.blocklist)),
    http.get("/api/root-folders", json(mockup.roots)),
    http.get("/api/plex-settings", json(mockup.plex)),
    http.get("/api/jellyfin-settings", json(makeJellyfinSettings())),
    http.get("/api/subtitle-settings", json(makeSubtitleSettings())),
    http.get("/api/metadata-settings", json(mockup.metadata)),
    http.get("/api/quality-profiles", json(mockup.qualityProfiles)),
    http.get("/api/metadata-profiles", json(mockup.metadataProfiles)),
    http.get("/api/users", json(mockup.users)),
    http.get("/api/webhooks-settings", json(mockup.webhooks)),
    http.get("/api/webhooks", json(mockup.subscribers)),
    http.get("/api/security-status", json(mockup.security)),
    http.get("/api/version", json({ version: mockup.version, profile: "release" })),
    http.get("/api/me/sessions", json(mockup.sessions)),
    http.get("/api/download-settings", json(mockup.downloadSettings)),
    http.get("/api/reconcile-settings", json(mockup.reconcileSettings)),
    http.post("/api/download-settings/apply-cutoff", ({ request }) =>
      new URL(request.url).searchParams.get("dry_run") === "true"
        ? HttpResponse.json(mockup.cutoffPreview)
        : HttpResponse.json({ ...mockup.cutoffPreview, sweep_id: "0f1e2d3c4b5a6978" }),
    ),
  ];
}
