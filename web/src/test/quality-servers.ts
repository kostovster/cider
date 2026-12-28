import { http, HttpResponse, type RequestHandler } from "msw";

import type {
  CleanupSettingsView,
  JellyfinSettingsView,
  MetadataProfileView,
  MetadataSettingsView,
  PlexSectionView,
  PlexSettingsView,
  QualityProfileView,
} from "@/lib/api";

const CREATED = 1_762_000_000;

function qualityProfile(
  id: number,
  overrides: Pick<QualityProfileView, "name" | "media_type" | "language" | "cutoff"> &
    Partial<QualityProfileView>,
): QualityProfileView {
  const preferred = overrides.preferred_order ?? [
    "BluRay1080p",
    "WebDl1080p",
    "BluRay720p",
    "WebDl720p",
  ];
  return {
    id,
    created_at: CREATED,
    seeded: true,
    title_count: 0,
    upgrade_allowed: true,
    preferred_order: preferred,
    allowed: overrides.allowed ?? [...preferred].reverse(),
    ...overrides,
  };
}

export const QUALITY_PROFILES_MOCKUP: readonly QualityProfileView[] = [
  qualityProfile(1, {
    name: "HD English",
    media_type: "movies",
    language: "en",
    cutoff: "WebDl1080p",
    title_count: 23,
  }),
  qualityProfile(2, {
    name: "HD English",
    media_type: "tv",
    language: "en",
    cutoff: "WebDl1080p",
    title_count: 43,
  }),
  qualityProfile(3, {
    name: "High Quality",
    media_type: "music",
    language: "any",
    cutoff: "Flac",
    title_count: 409,
    upgrade_allowed: false,
    preferred_order: ["Flac", "Mp3_320", "Mp3_V0"],
    allowed: ["Mp3_V0", "Mp3_320", "Flac"],
  }),
];

function metadataProfile(
  id: number,
  name: string,
  types: MetadataProfileView["allowed_release_types"],
): MetadataProfileView {
  return {
    id,
    name,
    kind: name,
    allowed_release_types: types,
    created_at: "2025-11-01T00:00:00Z",
    is_default: false,
    seeded: true,
  };
}

export const METADATA_PROFILES_MOCKUP: readonly MetadataProfileView[] = [
  metadataProfile(1, "Standard", ["Album", "Ep", "Live", "Soundtrack"]),
  metadataProfile(2, "Compilations", ["Album", "Ep", "Compilation", "Live", "Soundtrack"]),
  metadataProfile(3, "None", []),
];

export const PLEX_MOCKUP: PlexSettingsView = {
  url: "http://192.0.2.10:32400",
  has_token: true,
  movies_section: "1",
  series_section: "2",
  music_section: "3",
  genres_and_covers: false,
  updated_at: CREATED,
};

export const PLEX_SECTIONS_MOCKUP: readonly PlexSectionView[] = [
  { key: "1", title: "Movies", kind: "movies" },
  { key: "2", title: "TV Shows", kind: "series" },
  { key: "3", title: "Music", kind: "music" },
];

export const JELLYFIN_MOCKUP: JellyfinSettingsView = {
  url: null,
  has_api_key: false,
  updated_at: null,
};

export const METADATA_MOCKUP: MetadataSettingsView = {
  has_tmdb_api_key: true,
  tmdb_region: "US",
  musicbrainz_user_agent: "cider/0.48.2 ( owner@example.com )",
  updated_at: CREATED,
};

export const CLEANUP_MOCKUP: CleanupSettingsView = {
  enabled: true,
  report_only: false,
  cadence: "daily",
  schedule_time: "05:00",
  weekday: null,
  margin_hours: 48,
  watch_accounts: [],
  watch_quorum: 1,
  watch_quorum_rule: "half",
  updated_at: CREATED,
};

export interface MediaServersMockup {
  readonly plex: PlexSettingsView;
  readonly sections: readonly PlexSectionView[];
  readonly jellyfin: JellyfinSettingsView;
  readonly metadata: MetadataSettingsView;
}

export const MEDIA_SERVERS_MOCKUP: MediaServersMockup = {
  plex: PLEX_MOCKUP,
  sections: PLEX_SECTIONS_MOCKUP,
  jellyfin: JELLYFIN_MOCKUP,
  metadata: METADATA_MOCKUP,
};

const HEALTHY = { status: "healthy" } as const;

export function mediaServerHandlers(
  mockup: MediaServersMockup = MEDIA_SERVERS_MOCKUP,
): RequestHandler[] {
  return [
    http.get("/api/plex-settings", () => HttpResponse.json(mockup.plex)),
    http.post("/api/plex-settings/test", () => HttpResponse.json(HEALTHY)),
    http.post("/api/plex-settings/sections", () => HttpResponse.json(mockup.sections)),
    http.get("/api/jellyfin-settings", () => HttpResponse.json(mockup.jellyfin)),
    http.post("/api/jellyfin-settings/test", () => HttpResponse.json(HEALTHY)),
    http.get("/api/metadata-settings", () => HttpResponse.json(mockup.metadata)),
    http.post("/api/metadata-settings/test", () => HttpResponse.json(HEALTHY)),
    http.get("/api/cleanup", () => HttpResponse.json(CLEANUP_MOCKUP)),
    http.get("/api/cleanup/runs", () => HttpResponse.json([])),
    http.get("/api/cleanup/accounts", () => HttpResponse.json([])),
  ];
}

export function qualityHandlers({
  quality = QUALITY_PROFILES_MOCKUP,
  metadata = METADATA_PROFILES_MOCKUP,
}: {
  quality?: readonly QualityProfileView[];
  metadata?: readonly MetadataProfileView[];
} = {}): RequestHandler[] {
  return [
    http.get("/api/quality-profiles", () => HttpResponse.json(quality)),
    http.get("/api/metadata-profiles", () => HttpResponse.json(metadata)),
  ];
}
