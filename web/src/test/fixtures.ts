import { HttpResponse } from "msw";

import type {
  AcquisitionStatusView,
  AdminRequestView,
  AlbumDetailView,
  AlbumListItemView,
  AlbumView,
  ArtistDetailView,
  ArtistView,
  CalendarItem,
  CalendarTokenView,
  CreatedCalendarToken,
  EpisodeView,
  HomeView,
  Identity,
  IndexerFailureView,
  JellyfinSettingsView,
  MetadataProfileView,
  MovieView,
  OperatorIdentity,
  QualityProfileView,
  QueueItemView,
  ReleaseSearchView,
  ReleaseView,
  RootFolderView,
  SearchMissingView,
  SeasonDetailView,
  SeriesDetailView,
  SeriesView,
  SetupStatusView,
  SkippedSourceView,
  StuckGrabView,
  SubtitleLanguageView,
  SubtitleSettingsView,
  SubtitlesView,
  TitleDayView,
  TrackFileAggregateView,
  TrackView,
} from "@/lib/api";
import type {
  MeResponse,
  MovieBrowseDetailView,
  MovieCardView,
  RequestView,
  SeriesBrowseDetailView,
  SeriesCardView,
} from "@/lib/requestApi";
import type { components } from "@/types/api.gen";
import type { ReviewCandidate } from "@/lib/scanReview";

type Schemas = components["schemas"];

export function makeIdentity(overrides: Partial<OperatorIdentity> = {}): Identity {
  const user: OperatorIdentity = {
    id: 1,
    username: "operator",
    role: "admin",
    ...overrides,
  };
  return { kind: "operator", user };
}

export function makeSetupStatus(overrides: Partial<SetupStatusView> = {}): SetupStatusView {
  return {
    has_root_folder: false,
    has_download_client: false,
    has_indexer: false,
    has_tmdb_key: false,
    has_musicbrainz_contact: false,
    completed_at: null,
    ...overrides,
  };
}

/** The API's error envelope, `{ code, message }` plus `extra`, answered with `status`. */
export function apiError(
  status: number,
  code: string,
  message: string,
  extra?: Record<string, unknown>,
): Response {
  return HttpResponse.json({ code, message, ...extra }, { status });
}

export function loginUnauthorized(): Response {
  return apiError(401, "unauthorized", "unauthorized");
}

export function loginRateLimited(seconds: number): Response {
  const body: Schemas["LoginRateLimited"] = {
    code: "rate_limited",
    message: `too many sign-in attempts; seconds to wait: ${seconds}`,
    retry_after_secs: seconds,
  };
  return HttpResponse.json(body, { status: 429, headers: { "Retry-After": String(seconds) } });
}

export function makeJellyfinSettings(
  overrides: Partial<JellyfinSettingsView> = {},
): JellyfinSettingsView {
  return {
    url: null,
    has_api_key: false,
    updated_at: null,
    ...overrides,
  };
}

/** The subtitle settings of an installation that never saved them. */
export function makeSubtitleSettings(
  overrides: Partial<SubtitleSettingsView> = {},
): SubtitleSettingsView {
  return {
    make_subtitles: false,
    languages: [],
    url: null,
    has_api_key: false,
    translating_model: null,
    listening_model: null,
    updated_at: null,
    ...overrides,
  };
}

/** The settings of a cider that makes Spanish and Bulgarian subtitles, its models on the home network. */
export const SAVED_SUBTITLES: SubtitleSettingsView = {
  make_subtitles: true,
  languages: ["es", "bg"],
  url: "http://192.168.1.10:8086/v1",
  has_api_key: true,
  translating_model: "translategemma-27b",
  listening_model: "whisper-large-v3",
  updated_at: 1_798_625_000,
};

/** How many titles lack a language, `fromSound` of them with their English in the sound alone. */
export function lacking(
  language: SubtitleLanguageView,
  count: number,
  fromSound = 14,
): SubtitlesView["languages"][number] {
  return { language, lacking: count, from_text: count - fromSound, from_sound: fromSound };
}

/** A library of 131 videos, all looked at, before any subtitle was made. */
export function makeSubtitles(overrides: Partial<SubtitlesView> = {}): SubtitlesView {
  return {
    tools_missing: false,
    videos: 131,
    looked: 131,
    languages: [lacking("en", 14), lacking("es", 105), lacking("de", 110), lacking("bg", 126)],
    made: 0,
    models: null,
    now: null,
    ...overrides,
  };
}

/** The same library with 43 subtitles made for `SAVED_SUBTITLES` and an episode in the making. */
export function makeSubtitlesWorking(overrides: Partial<SubtitlesView> = {}): SubtitlesView {
  return makeSubtitles({
    languages: [lacking("en", 14), lacking("es", 84), lacking("de", 110), lacking("bg", 104)],
    made: 43,
    models: { state: "answering" },
    now: {
      media_type: "tv",
      title: "Harbor Lights S01E03",
      stage: { stage: "translating", language: "bg", done: 480, total: 1085 },
    },
    ...overrides,
  });
}

export const EMPTY_ROOT_FOLDER = {
  copies_accepted_at: null,
  title_count: 0,
  size_bytes: 0,
  free_bytes: null,
  state: "ready" as const,
  hardlink: [],
  hardlink_checked_at: null,
};

export const ROOT_FOLDER: RootFolderView = {
  ...EMPTY_ROOT_FOLDER,
  created_at: 1_700_000_000,
  id: 1,
  media_type: "movies",
  path: "/mnt/media/movies",
};

export const QUALITY_PROFILE: QualityProfileView = {
  allowed: ["WebDl1080p", "BluRay1080p"],
  created_at: 1_700_000_000,
  cutoff: "BluRay1080p",
  id: 1,
  language: "en",
  media_type: "movies",
  name: "HD English",
  preferred_order: ["BluRay1080p", "WebDl1080p"],
  seeded: true,
  title_count: 0,
  upgrade_allowed: true,
};

export function makeMovie(overrides: Partial<MovieView> = {}): MovieView {
  return {
    added_at: "2024-01-01T00:00:00Z",
    best_quality_reached: false,
    genres: ["Science Fiction"],
    id: 1,
    monitored: true,
    next_search_at: null,
    only_in_cinemas_since: null,
    quality: null,
    quality_profile_id: 1,
    release_gate: null,
    last_outcome: null,
    root_folder_id: 1,
    search_tier: null,
    seeks_better_copy: false,
    size_bytes: null,
    title: "Dune Part Two",
    tmdb_id: 693134,
    year: 2024,
    digital_release_at: "2024-04-16T00:00:00Z",
    state: "missing",
    ...overrides,
  };
}

export const METADATA_PROFILE: MetadataProfileView = {
  allowed_release_types: ["Album", "Ep"],
  created_at: "2024-01-01T00:00:00Z",
  id: 1,
  is_default: false,
  kind: "Standard",
  name: "Standard",
  seeded: true,
};

export function makeArtist(overrides: Partial<ArtistView> = {}): ArtistView {
  return {
    added_at: "2024-01-01T00:00:00Z",
    id: 1,
    metadata_profile_id: 1,
    monitored: true,
    name: "Radiohead",
    quality_profile_id: 1,
    root_folder_id: 1,
    sort_name: "Radiohead",
    mb_id: "a74b1b7f-71a5-4011-9441-d0b5e4122711",
    album_count: 0,
    monitored_album_count: 0,
    held_album_count: 0,
    complete_album_count: 0,
    missing_albums: [],
    state: "missing",
    ...overrides,
  };
}

export function makeAlbum(overrides: Partial<AlbumView> = {}): AlbumView {
  return {
    artist_id: 1,
    best_quality_reached: false,
    edition_judged_at: null,
    id: 1,
    monitored: true,
    release_type: "Album",
    title: "OK Computer",
    released_at: "1997-06-16T00:00:00Z",
    track_count: 0,
    have_track_count: 0,
    state: "missing",
    ...overrides,
  };
}

export function makeAlbumListItem(overrides: Partial<AlbumListItemView> = {}): AlbumListItemView {
  return {
    id: 1,
    artist_id: 1,
    artist_name: "Radiohead",
    title: "In Rainbows",
    monitored: true,
    quality: "Flac",
    released_at: "2007-10-10T00:00:00Z",
    track_count: 10,
    have_track_count: 10,
    state: "available",
    last_search_at: null,
    last_outcome: null,
    ...overrides,
  };
}

export function makeTrackView(overrides: Partial<TrackView> = {}): TrackView {
  return {
    id: 1,
    disc_number: 1,
    number: 1,
    title: "15 Step",
    duration_ms: 231_000,
    has_file: true,
    state: "available",
    ...overrides,
  };
}

export function makeTrackFileAggregate(
  overrides: Partial<TrackFileAggregateView> = {},
): TrackFileAggregateView {
  return {
    track_file_count: 10,
    quality: "Flac",
    latest_imported_at: "2024-05-01T10:00:00Z",
    total_size_bytes: 441_000_000,
    ...overrides,
  };
}

export function makeAlbumDetail(overrides: Partial<AlbumDetailView> = {}): AlbumDetailView {
  return {
    album: makeAlbum({ title: "In Rainbows", track_count: 10, have_track_count: 10 }),
    artist_id: 1,
    artist_name: "Radiohead",
    genres: [],
    files: makeTrackFileAggregate(),
    history: [],
    tracks: [makeTrackView()],
    ...overrides,
  };
}

export function makeArtistDetail(overrides: Partial<ArtistDetailView> = {}): ArtistDetailView {
  return {
    artist: makeArtist(),
    albums: [makeAlbum()],
    history: [],
    country: null,
    genres: [],
    image_url: null,
    bio: null,
    bio_source_url: null,
    track_total: 0,
    complete_album_count: 0,
    new_release_types: ["Album"],
    studio_albums_lacking: 0,
    ...overrides,
  };
}

export function makeSeriesView(overrides: Partial<SeriesView> = {}): SeriesView {
  return {
    added_at: "2024-01-01T00:00:00Z",
    aliases: [],
    id: 1,
    monitored: true,
    quality_profile_id: 1,
    root_folder_id: 1,
    status: "continuing",
    title: "Severance",
    tvdb_id: 371980,
    tmdb_id: 95396,
    year: 2022,
    network: "Apple TV+",
    season_count: 1,
    downloaded_episodes: 0,
    total_episodes: 0,
    missing_episodes: 0,
    next_airing: null,
    announced_season: null,
    state: "missing",
    ...overrides,
  };
}

export function makeEpisodeView(overrides: Partial<EpisodeView> = {}): EpisodeView {
  return {
    aired_at: "2024-01-19T00:00:00Z",
    best_quality_reached: false,
    has_file: false,
    id: 1,
    monitored: true,
    number: 1,
    removal: null,
    quality: null,
    season_id: 1,
    seeks_better_copy: false,
    series_id: 1,
    size_bytes: null,
    title: "Good News About Hell",
    state: "missing",
    ...overrides,
  };
}

export function makeSeasonDetailView(overrides: Partial<SeasonDetailView> = {}): SeasonDetailView {
  return {
    best_quality_reached: false,
    downloaded_episodes: 0,
    id: 1,
    monitored: true,
    number: 1,
    series_id: 1,
    total_episodes: 9,
    state: "missing",
    pack_fallback: false,
    ...overrides,
  };
}

export function makeSeriesDetailView(overrides: Partial<SeriesDetailView> = {}): SeriesDetailView {
  return {
    series: makeSeriesView(),
    new_seasons: { monitored: true, season_number: 2 },
    seasons: [makeSeasonDetailView()],
    recent_history: [],
    ...overrides,
  };
}

export function makeReleaseView(overrides: Partial<ReleaseView> = {}): ReleaseView {
  return {
    blocklisted: false,
    categories: [5000],
    download_url: "magnet:?xt=urn:btih:tv1",
    indexers: ["tpb"],
    leechers: 4,
    published_at: 1_716_000_000,
    quality: "WebDl1080p",
    release_id: "tv1",
    score: { components: { seeders: 50, resolution: 30 }, total: 80 },
    seeders: 60,
    served_by: "tpb",
    size_bytes: 1_073_741_824,
    title: "Severance S02E01 1080p WEB-DL",
    ...overrides,
  };
}

export function makeReleaseSearch(
  releases: ReleaseView[],
  failures: IndexerFailureView[] = [],
  skipped: SkippedSourceView[] = [],
): ReleaseSearchView {
  return { releases, failures, skipped };
}

export function makeCalendarEntry(
  overrides: Partial<CalendarItem<"episode">> = {},
): CalendarItem<"episode"> {
  return {
    kind: "episode",
    episode: makeEpisodeView(),
    season_number: 1,
    season_episode_count: 10,
    last_search_at: null,
    series: makeSeriesView(),
    ...overrides,
  };
}

export function makeCalendarMovie(
  overrides: Partial<CalendarItem<"movie">> = {},
): CalendarItem<"movie"> {
  return {
    kind: "movie",
    movie: makeMovie(),
    release: "digital",
    date: "2026-12-08T00:00:00+00:00",
    search: { kind: "on", release: "digital", at: "2026-12-08T00:00:00+00:00" },
    ...overrides,
  };
}

export function makeCalendarAlbum(
  overrides: Partial<CalendarItem<"album">> = {},
): CalendarItem<"album"> {
  return {
    kind: "album",
    id: 31,
    title: "Low Season",
    release_type: "Ep",
    cover_art_url: null,
    monitored: true,
    artist_id: 9,
    artist_name: "Axel Boman",
    date: "2026-12-04T00:00:00+00:00",
    track_count: 4,
    state: "upcoming",
    ...overrides,
  };
}

export function makeCalendarTokenView(
  overrides: Partial<CalendarTokenView> = {},
): CalendarTokenView {
  return {
    created_at: 1_700_000_000,
    expires_at: null,
    id: 1,
    last_used_at: null,
    name: "Apple Calendar",
    prefix: "cidertok",
    revoked: false,
    ...overrides,
  };
}

export function makeCreatedCalendarToken(
  overrides: Partial<CreatedCalendarToken> = {},
): CreatedCalendarToken {
  return {
    expires_at: null,
    id: 1,
    name: "Apple Calendar",
    prefix: "cidertok",
    token: "cidertok.s3cr3t-plaintext-shown-once",
    ...overrides,
  };
}

export function makeMeResponse(overrides: Partial<MeResponse> = {}): MeResponse {
  return {
    id: 1,
    username: "ivan",
    role: "user",
    auto_approve: false,
    email: null,
    thumb_url: null,
    ...overrides,
  };
}

export function makeEpisodesReady(
  ready: number,
  aired: number,
  nextAirsAt: string | null = null,
): Schemas["EpisodesReadyView"] {
  return { ready, aired, next_airs_at: nextAirsAt };
}

export function makeMovieCard(overrides: Partial<MovieCardView> = {}): MovieCardView {
  return {
    tmdb_id: 693134,
    title: "Dune: Part Two",
    year: 2024,
    overview: "Paul Atreides unites with the Fremen.",
    poster_url: "https://img.example/dune2.jpg",
    episodes: null,
    state: "missing",
    monitored: false,
    requested_by_me: false,
    requestable: true,
    ...overrides,
  };
}

export function makeSeriesCard(overrides: Partial<SeriesCardView> = {}): SeriesCardView {
  return {
    tvdb_id: 371980,
    tmdb_id: 95396,
    title: "Severance",
    year: 2022,
    overview: "Mark leads a team whose memories are surgically divided.",
    poster_url: "https://img.example/severance.jpg",
    episodes: null,
    state: "missing",
    monitored: false,
    requested_by_me: false,
    requestable: true,
    ...overrides,
  };
}

export function makeMovieBrowseDetail(
  overrides: Partial<MovieBrowseDetailView> = {},
): MovieBrowseDetailView {
  return {
    tmdb_id: 693134,
    title: "Dune: Part Two",
    year: 2024,
    overview: "Paul Atreides unites with the Fremen.",
    poster_url: "https://img.example/dune2.jpg",
    backdrop_url: "https://img.example/dune2-bg.jpg",
    genres: ["Science Fiction"],
    runtime_minutes: 166,
    trailer_key: null,
    cast: ["Timothée Chalamet", "Zendaya"],
    certification: "PG-13",
    only_in_cinemas_since: null,
    next_release: null,
    episodes: null,
    state: "missing",
    monitored: false,
    requested_by_me: false,
    requestable: true,
    ...overrides,
  };
}

export function makeSeriesBrowseDetail(
  overrides: Partial<SeriesBrowseDetailView> = {},
): SeriesBrowseDetailView {
  const series = {
    tvdb_id: 371980,
    tmdb_id: 95396,
    title: "Severance",
    year: 2022,
    overview: "Mark leads a team whose memories are surgically divided.",
    poster_url: "https://img.example/severance.jpg",
    backdrop_url: "https://img.example/severance-bg.jpg",
    genres: ["Drama", "Mystery"],
    network: "Apple TV+",
    season_states: [
      {
        number: 1,
        episode_count: 10,
        episodes: null,
        requested: false,
        wanted: false,
        requestable: true,
      },
      {
        number: 2,
        episode_count: 10,
        episodes: null,
        requested: false,
        wanted: false,
        requestable: true,
      },
    ],
    trailer_key: null,
    cast: ["Adam Scott", "Britt Lower"],
    certification: "TV-MA",
    status: "continuing",
    season_count: 2,
    episode_count: 18,
    episodes: null,
    state: "missing" as const,
    monitored: false,
    requested_by_me: false,
    requestable: true,
    ...overrides,
  };
  // As the server serves them: a series that takes no request has no open season.
  const season_states = series.season_states.map((season) => ({
    ...season,
    requestable: season.requestable && series.requestable,
  }));
  return {
    whole_series_requestable:
      series.requestable &&
      season_states.every(({ number, requestable }) => number === 0 || requestable),
    ...series,
    season_states,
  };
}

// A request nothing has arrived for, unless `overrides` say it has.
export function makeRequestView(overrides: Partial<RequestView> = {}): RequestView {
  const { status = "pending" } = overrides;
  return {
    id: 1,
    kind: "movie",
    status: "pending",
    title: "Dune: Part Two",
    year: 2024,
    poster_url: "https://img.example/dune2.jpg",
    tmdb_id: 693134,
    tvdb_id: null,
    season_partial: [],
    decline_reason: null,
    created_at: 1_700_000_000,
    action: status === "pending" || status === "approved" ? "cancel" : null,
    ...overrides,
  };
}

export function makeAdminRequestView(overrides: Partial<AdminRequestView> = {}): AdminRequestView {
  return {
    id: 1,
    kind: "movie",
    status: "pending",
    requester_id: 1,
    title: "Dune: Part Two",
    year: 2024,
    poster_url: "https://img.example/dune2.jpg",
    tmdb_id: 693134,
    tvdb_id: null,
    season_partial: [],
    decided_at: null,
    decided_by: null,
    decline_reason: null,
    created_at: 1_700_000_000,
    ...overrides,
  };
}

export function makeUserView(overrides: Partial<Schemas["UserView"]> = {}): Schemas["UserView"] {
  return {
    id: 1,
    username: "ivan",
    role: "user",
    auto_approve: false,
    api_key_count: 0,
    service_account: false,
    ...overrides,
  };
}

export function makeApiKeyView(
  overrides: Partial<Schemas["ApiKeyView"]> = {},
): Schemas["ApiKeyView"] {
  return {
    id: 3,
    name: "home-assistant",
    prefix: "AbCd1234",
    created_at: 1_700_000_000,
    last_used_at: null,
    ...overrides,
  };
}

export function makeReviewCandidate(overrides: Partial<ReviewCandidate> = {}): ReviewCandidate {
  return {
    id: "tmdb:603",
    title: "The Matrix",
    artist: null,
    year: 1999,
    poster_url: "https://img.test/matrix.jpg",
    release_type: null,
    score: 0.96,
    why: null,
    ...overrides,
  };
}

export function makeReviewItem(
  overrides: Partial<Schemas["ReviewItemView"]> = {},
): Schemas["ReviewItemView"] {
  return {
    id: 1,
    media_type: "movie",
    path: "/movies/The Matrix (1999)/The Matrix.mkv",
    parsed_guess: { title: "The Matrix", year: 1999 },
    candidates: [makeReviewCandidate()],
    created_at: 1_700_000_000,
    folder: { file_count: 1, size_bytes: 8_400_000_000, formats: ["MKV"] },
    ...overrides,
  };
}

export function makeReviewPage(
  overrides: Partial<Schemas["ReviewPage"]> = {},
): Schemas["ReviewPage"] {
  const items = overrides.items ?? [makeReviewItem()];
  return { items, total: items.length, limit: 20, offset: 0, ...overrides };
}

export function makeScanIdle(): Schemas["ScanStatusView"] {
  return {
    state: "completed",
    total_seen: 223,
    confident: 78,
    needs_review: 5,
    no_match: 0,
    tidied_albums: 0,
    named_songs: 0,
    naming: null,
    deferred: 0,
    roots: [],
  };
}

const TERABYTE = 1_000_000_000_000;

export function makeArrived(overrides: Partial<HomeView["arrived"]> = {}): HomeView["arrived"] {
  return { movies: [], series: [], albums: 0, ...overrides };
}

// A Home with no condition and nothing new, over the Home mockups' library.
export function makeHomeView(overrides: Partial<HomeView> = {}): HomeView {
  return {
    attention: {
      clients_not_answering: [],
      root_folders_unusable: [],
      setup_gaps: [],
      source_sitting_out: [],
      subtitles_not_answering: null,
      review_pending: null,
      scan_waiting: null,
      grabs_stuck: null,
      hardlinks_unavailable: [],
      movies_missing: null,
      albums_missing: null,
      titles_got_nothing: null,
    },
    arrived: makeArrived(),
    library: {
      movies: 23,
      series: 43,
      artists: 409,
      albums: 2539,
      has_titles: true,
      free_bytes: 11.3 * TERABYTE,
    },
    settings_health: { failing_sources: 0, failing_clients: 0 },
    ...overrides,
  };
}

export function makeQueueItem(overrides: Partial<QueueItemView> = {}): QueueItemView {
  return {
    id: "hash",
    name: "Some.Release",
    client: "qbit",
    category: "cider",
    progress: 0,
    state: { kind: "queued" },
    size_bytes: 100,
    downloaded_bytes: 0,
    speed_bytes_per_sec: 0,
    save_path: "/data",
    ...overrides,
  };
}

export function makeStuckGrab(overrides: Partial<StuckGrabView> = {}): StuckGrabView {
  return {
    grab_id: 1,
    title: "Some.Release",
    target: null,
    client: "slskd",
    queue_id: "stuck",
    grabbed_at: 1_762_000_000,
    last_progress_at: null,
    ...overrides,
  };
}

export function makeTitleDay(overrides: Partial<TitleDayView> = {}): TitleDayView {
  return {
    key: "1.1.1",
    day: "2026-11-01",
    mediaType: "movie",
    titleId: 1,
    title: "Title",
    artist: null,
    episodeId: null,
    seasonNumber: null,
    episodeNumber: null,
    episodeTitle: null,
    outcome: "imported",
    count: 1,
    copies: 0,
    reasons: [],
    ...overrides,
  };
}

// A Search missing run that considered one item and grabbed nothing.
export function makeSearchMissingView(
  overrides: Partial<SearchMissingView> = {},
): SearchMissingView {
  return {
    considered: 1,
    errored: 0,
    grabbed: 0,
    rejected: 0,
    unmatched: 0,
    unreached: 0,
    ...overrides,
  };
}

// The use fields of an indexer with no imported grab, no search and no run of failures.
export const NO_INDEXER_USE = {
  imported_count: 0,
  avg_search_ms: null,
  last_search_at: null,
  sit_out: null,
  download_client_id: null,
} as const;

// R2-05 and R2-06's profile: HD English, which wants WEB-DL 1080p in English.
export const HD_ENGLISH: QualityProfileView = { ...QUALITY_PROFILE, cutoff: "WebDl1080p" };

export function makeAcquisitionStatus(
  overrides: Partial<AcquisitionStatusView> = {},
): AcquisitionStatusView {
  return {
    verdict: "searching",
    gates: [],
    last_search_at: null,
    next_search_at: null,
    search_tier: "regular",
    recent_failures: [],
    failures_total: 0,
    blocklisted: [],
    blocklisted_total: 0,
    judged: [],
    judged_total: 0,
    skipped_sources: [],
    season: null,
    last_outcome: null,
    ...overrides,
  };
}
