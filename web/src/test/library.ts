import { http, HttpResponse, type JsonBodyType, type RequestHandler } from "msw";

import type {
  BrowseSettingsView,
  CleanupAccount,
  CleanupRunView,
  CleanupSettingsView,
  HomeView,
  LibraryLayoutView,
  LibraryMediaView,
  LibrarySettingsView,
  ManualCleanupRun,
  PlexSettingsView,
  RootFolderHardlinkView,
  RootFolderView,
  ScanStatusView,
  SubtitleSettingsView,
  SubtitlesView,
} from "@/lib/api";
import {
  EMPTY_ROOT_FOLDER,
  makeHomeView,
  makeSubtitles,
  makeSubtitleSettings,
} from "@/test/fixtures";
import { HOME_MOCKUP_ATTENTION } from "@/test/mockups/home";
import { makeLibraryLayout } from "@/test/mockups/library-layout";

// Everything Settings › Library reads, as R4-04 draws it.
export interface LibraryMockup {
  readonly home: HomeView;
  readonly roots: RootFolderView[];
  readonly scan: ScanStatusView;
  readonly settings: LibrarySettingsView;
  readonly layout: LibraryLayoutView;
  readonly subtitleSettings: SubtitleSettingsView;
  readonly subtitles: SubtitlesView;
  readonly cleanup: CleanupSettingsView;
  readonly runs: CleanupRunView[];
  readonly manualRun: ManualCleanupRun;
  readonly accounts: CleanupAccount[];
  readonly browse: BrowseSettingsView;
  readonly plex: PlexSettingsView;
}

const GB = 1_000_000_000;
const TB = 1_000 * GB;
const ADDED = 1_762_000_000;
const RUNS_KEPT = 20;

// A local time as Unix seconds: `days` before `now`'s day, at the clock time given.
function localSecs(now: Date, days: number, hour: number, minute: number): number {
  const at = new Date(now.getFullYear(), now.getMonth(), now.getDate() - days, hour, minute);
  return Math.floor(at.getTime() / 1000);
}

function on(month: number, day: number, hour: number, minute: number): number {
  return Math.floor(new Date(2026, month - 1, day, hour, minute).getTime() / 1000);
}

function check(
  client: string,
  state: RootFolderHardlinkView["state"],
  downloads: string | null,
  reason: string | null = null,
): RootFolderHardlinkView {
  return { client, state, downloads, reason };
}

function root(
  id: number,
  path: string,
  mediaType: LibraryMediaView,
  held: { titles: number; bytes: number },
  hardlink: RootFolderHardlinkView[],
): RootFolderView {
  return {
    ...EMPTY_ROOT_FOLDER,
    id,
    path,
    media_type: mediaType,
    created_at: ADDED,
    title_count: held.titles,
    size_bytes: held.bytes,
    free_bytes: 11.3 * TB,
    hardlink,
    hardlink_checked_at: on(11, 9, 22, 3),
  };
}

const QBITTORRENT = "/library/downloads";
const SLSKD = "/library/soulseek";

// R4-04's three root folders: movies and series hard-link, music copies from both clients.
export function makeLibraryRoots(): RootFolderView[] {
  return [
    root(1, "/library/movies", "movies", { titles: 23, bytes: 76 * GB }, [
      check("qBittorrent", "linked", QBITTORRENT),
    ]),
    root(2, "/library/tv", "tv", { titles: 43, bytes: 82 * GB }, [
      check("qBittorrent", "linked", QBITTORRENT),
    ]),
    root(3, "/music", "music", { titles: 409, bytes: 543 * GB }, [
      check("qBittorrent", "copies", QBITTORRENT),
      check("slskd", "copies", SLSKD),
    ]),
  ];
}

// R4-04's last scan: Mon 2 Nov at 17:47, 88 s, 2,242 seen and 17 sent to review.
export function makeLastScan(): ScanStatusView {
  const started = on(11, 2, 17, 47);
  return {
    state: "completed",
    total_seen: 2242,
    confident: 0,
    needs_review: 17,
    no_match: 0,
    tidied_albums: 0,
    named_songs: 0,
    naming: null,
    deferred: 0,
    started_at: started,
    finished_at: started + 88,
    error: null,
    updated_at: started + 88,
    waiting_on: null,
    roots: [],
  };
}

// R3-05 frame 2: movies and series wait for a TMDB key while music scans, six minutes in.
export function makeLibraryScanRunning(now: Date): ScanStatusView {
  const started = Math.floor(now.getTime() / 1000) - 6 * 60;
  return {
    state: "running",
    total_seen: 1312,
    confident: 1288,
    needs_review: 19,
    no_match: 5,
    tidied_albums: 0,
    named_songs: 0,
    naming: null,
    deferred: 14,
    waiting_on:
      "movie library disabled: set a TMDB API key in Settings → Media servers; tv library disabled: set a TMDB API key in Settings → Media servers. The other root folders are still being scanned.",
    started_at: started,
    finished_at: null,
    error: null,
    updated_at: started + 6 * 60,
    roots: [
      {
        path: "/library/movies",
        media_type: "movies",
        walk: { phase: "waiting", waiting_for: "tmdb_api_key" },
        done: 0,
        total: 49,
      },
      {
        path: "/library/tv",
        media_type: "tv",
        walk: { phase: "waiting", waiting_for: "tmdb_api_key" },
        done: 0,
        total: 50,
      },
      {
        path: "/music",
        media_type: "music",
        walk: { phase: "scanning" },
        done: 1312,
        total: 3101,
      },
    ],
  };
}

// The mockup's household: five Plex accounts, every one counted.
const CLEANUP_ACCOUNTS: CleanupAccount[] = [
  { id: 1, name: "owner" },
  { id: 2, name: "kim" },
  { id: 3, name: "Robin" },
  { id: 4, name: "alex" },
  { id: 5, name: "jo" },
];

// R4-04's policy: Delete watched, daily at 05:00, 48 hours after the last watch, 3 of 5.
export function makeCleanupPolicy(): CleanupSettingsView {
  return {
    cadence: "daily",
    enabled: true,
    report_only: false,
    margin_hours: 48,
    schedule_time: "05:00",
    updated_at: ADDED,
    watch_accounts: CLEANUP_ACCOUNTS,
    watch_quorum: 3,
    watch_quorum_rule: "half",
    weekday: null,
  };
}

// R4-04's runs, newest first: one each day at 05:00 for 20 days, none deleting anything.
export function makeCleanupRuns(now: Date): CleanupRunView[] {
  return Array.from({ length: RUNS_KEPT }, (_, i) => ({
    id: RUNS_KEPT - i,
    mode: "execute",
    ran_at: localSecs(now, i, 5, 0),
    report: { accounts: CLEANUP_ACCOUNTS, episodes: [], movies: [], reason: null, skipped: 0 },
  }));
}

// Settings › Library as round 3 draws it, on the 01-home Home (five folders wait for review).
export function makeLibraryMockup(now: Date): LibraryMockup {
  return {
    home: makeHomeView({
      attention: HOME_MOCKUP_ATTENTION,
      settings_health: { failing_sources: 1, failing_clients: 0 },
    }),
    roots: makeLibraryRoots(),
    scan: makeLastScan(),
    settings: { tidy_music_folders: false, tag_music_files: false, updated_at: null },
    layout: makeLibraryLayout(),
    subtitleSettings: makeSubtitleSettings(),
    subtitles: makeSubtitles(),
    cleanup: makeCleanupPolicy(),
    runs: makeCleanupRuns(now),
    manualRun: { state: "idle" },
    accounts: CLEANUP_ACCOUNTS,
    browse: { roots: ["/library/tv", "/library/movies", "/music", "/library/downloads"] },
    plex: { url: "http://127.0.0.1:32400", has_token: true, genres_and_covers: false },
  };
}

const json = (body: JsonBodyType) => () => HttpResponse.json(body);

// Answers every read Settings › Library makes, but `/api/me` and `/ws`.
export function libraryHandlers(mockup: LibraryMockup): RequestHandler[] {
  return [
    http.get("/api/home", json(mockup.home)),
    http.get("/api/root-folders", json(mockup.roots)),
    http.get("/api/library/scan", json(mockup.scan)),
    http.get("/api/library-settings", json(mockup.settings)),
    http.get("/api/library/layout", json(mockup.layout)),
    http.get("/api/subtitle-settings", json(mockup.subtitleSettings)),
    http.get("/api/subtitles", json(mockup.subtitles)),
    http.get("/api/cleanup", json(mockup.cleanup)),
    http.get("/api/cleanup/runs", json(mockup.runs)),
    http.get("/api/cleanup/run", json(mockup.manualRun)),
    http.get("/api/cleanup/accounts", json(mockup.accounts)),
    http.get("/api/browse-settings", json(mockup.browse)),
    http.get("/api/plex-settings", json(mockup.plex)),
  ];
}
