import { http, HttpResponse } from "msw";

import type {
  AcquisitionStatusView,
  AdminRequestView,
  AlbumDetailView,
  AlbumListItemView,
  AlbumView,
  ArtistDetailView,
  ArtistView,
  CalendarItem,
  CalendarItemView,
  CalendarTokenView,
  CreatedCalendarToken,
  DownloadsView,
  EpisodeFileView,
  EpisodeHistoryView,
  EpisodeView,
  HistoryLineView,
  HomeView,
  Identity,
  IndexerFailureView,
  IndexerView,
  ManualImportDownloadView,
  ManualImportFileView,
  JellyfinSettingsView,
  MetadataProfileView,
  MovieCandidateView,
  MovieView,
  OperatorIdentity,
  QualityProfileView,
  QueueItemView,
  ReleaseSearchView,
  ReleaseView,
  RootFolderView,
  SearchMissingView,
  SeasonDetailView,
  SeriesCandidateView,
  SeriesDetailView,
  SeriesView,
  SetupStatusView,
  SkippedSourceView,
  StuckGrabView,
  TitleDayView,
  TrackFileAggregateView,
  TrackFileView,
  TrackView,
  UserView,
} from "@/lib/api";
import type {
  MeResponse,
  MovieBrowseDetailView,
  MovieCardView,
  RequestView,
  SeriesBrowseDetailView,
  SeriesCardView,
} from "@/lib/requestApi";
import type { ArrivedSeries } from "@/lib/arrived";
import { addDays, dayKey } from "@/lib/calendarDates";
import type { components } from "@/types/api.gen";
import type { ReviewCandidate } from "@/lib/scanReview";

type Schemas = components["schemas"];

// Sourced from the generated client so the fixtures — and the tests that import this alias — stay pinned to the wire contract.
export type LibraryState = Schemas["LibraryState"];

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

// Local noon `days` from `now`, so a drawn day ("3 Dec") reads the same all day.
function dayFrom(now: Date, days: number): string {
  const day = new Date(now.getFullYear(), now.getMonth(), now.getDate() + days, 12);
  return day.toISOString();
}

// `now`'s day at a drawn clock time.
function clockOn(now: Date, hours: number, minutes: number, days = 0): string {
  return new Date(
    now.getFullYear(),
    now.getMonth(),
    now.getDate() + days,
    hours,
    minutes,
  ).toISOString();
}

function nothingFound(since: string): Schemas["LastSearchOutcomeView"] {
  return { since, season_pack: false, result: { reason: "no_results" } };
}

function awaiting(
  release: Schemas["AwaitedReleaseView"] | null,
  opensAt: string | null,
): Schemas["ReleaseGateView"] {
  return { release, opens_at: opensAt };
}

export const MOVIES_ROOT_FOLDER: RootFolderView = { ...ROOT_FOLDER, path: "/library/movies" };

// The R2-01 library at `now`: 23 movies, 12 monitored ones with no file (4 searched and missing, 8 not out yet), one unmonitored, in the drawn order of Date added.
export function makeMoviesMockup(now: Date): MovieView[] {
  const searched = clockOn(now, 10, 12);
  const missing = (title: string, daily: boolean): Partial<MovieView> => ({
    title,
    year: 2026,
    state: "missing",
    last_search_at: searched,
    last_outcome: nothingFound(searched),
    next_search_at: daily ? clockOn(now, 6, 0, 1) : clockOn(now, 14, 12),
    search_tier: daily ? "daily" : "regular",
  });
  const upcoming = (title: string, gate: Schemas["ReleaseGateView"]): Partial<MovieView> => ({
    title,
    year: 2026,
    state: "upcoming",
    release_gate: gate,
  });
  const filed = (title: string, year: number, quality: string, gb: number): Partial<MovieView> => ({
    title,
    year,
    state: "available",
    quality,
    size_bytes: Math.round(gb * GB),
  });
  const drawn: readonly (readonly [Partial<MovieView>, number])[] = [
    [upcoming("Wild Horse Nine", awaiting("digital", dayFrom(now, 17))), -19],
    [{ ...filed("Ali G: Who Iz I?", 2026, "WebDl1080p", 2.4), monitored: false }, -23],
    [filed("Harry Potter and the Deathly Hallows: Part 2", 2011, "BluRay1080p", 9.8), -28],
    [filed("Harry Potter and the Deathly Hallows: Part 1", 2010, "BluRay1080p", 10.4), -28],
    [filed("Harry Potter and the Order of the Phoenix", 2007, "BluRay1080p", 10.1), -28],
    [filed("Harry Potter and the Prisoner of Azkaban", 2004, "BluRay1080p", 10.7), -28],
    [filed("Harry Potter and the Chamber of Secrets", 2002, "BluRay1080p", 12.0), -28],
    [filed("Star Wars: The Rise of Skywalker", 2019, "BluRay1080p", 11.2), -31],
    [filed("Star Wars: The Last Jedi", 2017, "BluRay1080p", 12.4), -31],
    [filed("Star Wars: The Force Awakens", 2015, "BluRay1080p", 11.6), -31],
    [missing("Wildwood", false), -33],
    [missing("Klara and the Sun", false), -33],
    [filed("The Odyssey", 2026, "WebDl1080p", 6.3), -38],
    [filed("Harry Potter and the Philosopher's Stone", 2001, "BluRay1080p", 9.9), -40],
    [missing("Supergirl", true), -41],
    [missing("Disclosure Day", true), -42],
    [upcoming("Avatar Aang: The Last Airbender", awaiting("digital", dayFrom(now, 22))), -43],
    [upcoming("The Death of Robin Hood", awaiting("digital", dayFrom(now, 30))), -44],
    [upcoming("Masters of the Universe", awaiting("digital", dayFrom(now, 36))), -45],
    [upcoming("The Invite", awaiting("digital", dayFrom(now, 51))), -46],
    [upcoming("Primetime", awaiting("cinema", dayFrom(now, 4))), -47],
    [upcoming("Backrooms", awaiting(null, null)), -48],
    [upcoming("Toy Story 5", awaiting(null, null)), -49],
  ];
  return drawn.map(([view, addedDays], i) =>
    makeMovie({
      id: i + 1,
      tmdb_id: 900_000 + i,
      poster_url: null,
      digital_release_at: null,
      // Same-day additions keep the drawn order: a minute apart, newest first.
      added_at: new Date(Date.parse(dayFrom(now, addedDays)) - i * 60_000).toISOString(),
      ...view,
    }),
  );
}

export interface MoviePageMockup {
  readonly movie: MovieView;
  readonly acquisition: AcquisitionStatusView;
  readonly history: Schemas["MovieHistoryView"][];
}

const FLUX = "Wildwood.2026.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX";
const ETHEL = "Wildwood 2026 1080p WEB h264-ETHEL";
const STALLED = "stalled: no download progress within the stall TTL";

// R2-02 desktop at `now`: Wildwood, searched today at 10:12 with both releases it found blocklisted, next search 14:12, eight history events.
export function makeWildwoodMockup(now: Date): MoviePageMockup {
  const searched = clockOn(now, 10, 12);
  const movie = makeMovie({
    id: 11,
    tmdb_id: 1_084_242,
    imdb_id: "tt31193180",
    title: "Wildwood",
    year: 2026,
    genres: ["Animation", "Family"],
    runtime_minutes: 101,
    state: "missing",
    in_cinemas_at: dayFrom(now, -59),
    digital_release_at: dayFrom(now, -19),
    physical_release_at: dayFrom(now, 23),
    added_at: dayFrom(now, -33),
    last_search_at: searched,
    next_search_at: clockOn(now, 14, 12),
    search_tier: "regular",
    overview:
      "A young girl ventures into an enchanted forest to rescue her baby brother, who was carried off by a murder of crows.",
    last_outcome: {
      since: searched,
      season_pack: false,
      result: { reason: "all_blocklisted", candidates: 2 },
    },
  });
  const blocked = (id: number, release: string): Schemas["BlocklistedReleaseView"] => ({
    id,
    release_id: `rid-${id}`,
    release_title: release,
    reason: STALLED,
    indexer: "The Pirate Bay",
    blocklisted_at: Math.floor(Date.parse(dayFrom(now, -10)) / 1000) - id,
  });
  const event = (
    id: number,
    kind: string,
    detail: string,
    days: number,
  ): Schemas["MovieHistoryView"] => ({
    id,
    movie_id: movie.id,
    event: kind,
    detail,
    created_at: dayFrom(now, days),
  });
  return {
    movie,
    acquisition: makeAcquisitionStatus({
      verdict: "searching",
      last_search_at: searched,
      next_search_at: clockOn(now, 14, 12),
      search_tier: "regular",
      last_outcome: movie.last_outcome,
      blocklisted: [blocked(1, FLUX), blocked(2, ETHEL)],
      blocklisted_total: 2,
    }),
    history: [
      event(8, "failed", STALLED, -10),
      event(7, "grabbed", FLUX, -11),
      event(6, "failed", STALLED, -12),
      event(5, "grabbed", FLUX, -13),
      event(4, "failed", STALLED, -15),
      event(3, "grabbed", ETHEL, -16),
      event(2, "failed", STALLED, -17),
      event(1, "grabbed", ETHEL, -18),
    ],
  };
}

// R2-02 phone at `now`: Wild Horse Nine, waiting for its digital release in 17 days, never searched, no history.
export function makeWildHorseNineMockup(now: Date): MoviePageMockup {
  const movie = makeMovie({
    id: 1,
    tmdb_id: 1_100_782,
    imdb_id: "tt32041016",
    title: "Wild Horse Nine",
    year: 2026,
    genres: ["Comedy", "Thriller"],
    runtime_minutes: 117,
    state: "upcoming",
    in_cinemas_at: dayFrom(now, -65),
    digital_release_at: dayFrom(now, 17),
    physical_release_at: dayFrom(now, 36),
    added_at: dayFrom(now, -19),
    release_gate: awaiting("digital", dayFrom(now, 17)),
    overview:
      "Shortly before the 1973 Chilean coup, CIA agents Chris and Lee are dispatched from Santiago to Easter Island by their bureau chief, MJ. Amongst the island's statues they find a plot far stranger than the one they were sent to stop.",
  });
  return {
    movie,
    acquisition: makeAcquisitionStatus({
      verdict: "waiting",
      search_tier: null,
      gates: [{ kind: "waiting_for_release", ...awaiting("digital", dayFrom(now, 17)) }],
    }),
    history: [],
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

export interface UpcomingMockup {
  // The last 7 days.
  readonly past: CalendarItemView[];
  // Today and the next 4 weeks.
  readonly next: CalendarItemView[];
  // The 4 weeks after.
  readonly after: CalendarItemView[];
}

function localDay(
  now: Date,
  { days, hours = 0, minutes = 0 }: { days: number; hours?: number; minutes?: number },
): string {
  return new Date(
    now.getFullYear(),
    now.getMonth(),
    now.getDate() + days,
    hours,
    minutes,
  ).toISOString();
}

const GIGABYTE = 1_000_000_000;

// The R3-20 mockup's data: its days are offsets from the drawn today, Wed 11 Nov.
export function makeUpcomingMockup(now: Date): UpcomingMockup {
  const at = (days: number) => localDay(now, { days });
  const southPark = makeSeriesView({
    id: 11,
    title: "South Park",
    network: "Comedy Central",
    last_search_at: localDay(now, { days: 0, hours: 9, minutes: 30 }),
  });
  const tulsaKing = makeSeriesView({ id: 12, title: "Tulsa King", network: "Paramount+" });
  const mobLand = makeSeriesView({ id: 13, title: "MobLand", network: "Paramount+" });
  const visionQuest = makeSeriesView({ id: 14, title: "VisionQuest", network: "Disney+" });
  const altruists = makeSeriesView({ id: 15, title: "The Altruists", network: "Netflix" });
  const bladeRunner = makeSeriesView({
    id: 16,
    title: "Blade Runner 2099",
    network: "Prime Video",
  });
  const episode = (
    series: SeriesView,
    {
      season,
      number,
      day,
      entry = {},
      ...rest
    }: Partial<EpisodeView> & {
      season: number;
      number: number;
      day: number;
      entry?: Partial<CalendarItem<"episode">>;
    },
  ) =>
    makeCalendarEntry({
      season_number: season,
      series,
      ...entry,
      episode: makeEpisodeView({
        id: series.id * 1_000 + season * 100 + number,
        series_id: series.id,
        number,
        title: null,
        aired_at: at(day),
        state: day < 0 ? "available" : "upcoming",
        ...rest,
      }),
    });
  const arrived = (bytes: number): Partial<EpisodeView> => ({ has_file: true, size_bytes: bytes });
  const drop = (series: SeriesView, day: number) =>
    Array.from({ length: 8 }, (_, i) =>
      episode(series, { season: 1, number: i + 1, day, entry: { season_episode_count: 8 } }),
    );
  const movie = (
    id: number,
    title: string,
    day: number,
    rest: Partial<CalendarItem<"movie">>,
    view: Partial<MovieView> = {},
  ) =>
    makeCalendarMovie({
      movie: makeMovie({ id, title, poster_url: null, state: "upcoming", ...view }),
      date: at(day),
      ...rest,
    });
  return {
    past: [
      movie(
        21,
        "Wild Horse Nine",
        -5,
        { release: "cinema", search: { kind: "open" } },
        { state: "missing", only_in_cinemas_since: at(-5) },
      ),
      episode(tulsaKing, {
        season: 4,
        number: 4,
        day: -5,
        title: "Square One",
        ...arrived(1.8 * GIGABYTE),
      }),
      episode(mobLand, {
        season: 2,
        number: 8,
        day: -5,
        title: "We Don’t Talk Anymore",
        ...arrived(3.2 * GIGABYTE),
      }),
      episode(visionQuest, {
        season: 1,
        number: 8,
        day: -1,
        title: "Forever",
        ...arrived(806_000_000),
      }),
    ],
    next: [
      episode(southPark, {
        season: 29,
        number: 5,
        day: 0,
        title: "We Be Clubbin’",
        state: "missing",
        entry: { last_search_at: localDay(now, { days: 0, hours: 8, minutes: 4 }) },
      }),
      episode(tulsaKing, { season: 4, number: 5, day: 2, title: "Dinosaurs" }),
      episode(mobLand, { season: 2, number: 9, day: 2, title: "Nervous Breakdown" }),
      movie(
        22,
        "The Odyssey",
        6,
        { release: "digital_and_physical", search: null },
        { state: "available" },
      ),
      ...drop(altruists, 8),
      movie(23, "The Hunger Games: Sunrise on the Reaping", 9, {
        release: "cinema",
        search: { kind: "on", release: "cinema", at: at(9) },
      }),
      episode(tulsaKing, { season: 4, number: 6, day: 9, title: "Racket Club" }),
      episode(mobLand, { season: 2, number: 10, day: 9 }),
      ...drop(bladeRunner, 14),
      episode(southPark, { season: 29, number: 6, day: 14 }),
      episode(tulsaKing, { season: 4, number: 7, day: 16, title: "Black Diamonds" }),
      makeCalendarAlbum({
        id: 31,
        title: "Sunrise Choir",
        release_type: "Album",
        artist_id: 9,
        artist_name: "Caribou",
        date: at(16),
        track_count: 10,
      }),
      episode(tulsaKing, { season: 4, number: 8, day: 23 }),
      makeCalendarAlbum({ id: 32, date: at(23) }),
      movie(24, "Clayface", 27, {
        release: "digital",
        search: { kind: "on", release: "digital", at: at(27) },
      }),
      movie(
        25,
        "Wildwood",
        27,
        { release: "digital", search: { kind: "open" } },
        {
          state: "missing",
          only_in_cinemas_since: at(-12),
          last_search_at: localDay(now, { days: 0, hours: 6, minutes: 30 }),
        },
      ),
    ],
    after: [
      episode(tulsaKing, { season: 4, number: 9, day: 30 }),
      episode(mobLand, { season: 2, number: 11, day: 30 }),
      episode(tulsaKing, { season: 4, number: 10, day: 37 }),
      episode(southPark, { season: 29, number: 7, day: 42 }),
    ],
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

export function makeBootstrapStatus(
  overrides: Partial<Schemas["BootstrapStatus"]> = {},
): Schemas["BootstrapStatus"] {
  return {
    needed: false,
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

const MB = 1_000_000;

const MUSHROOM_JAZZ_TRACKS = [
  ["Bosha Nova", 22.5],
  ["Remember Me", 18.7],
  ["Get This", 29.7],
  ["Pick Me Up", 19.8],
  ["Gibby Music", 37.0],
  ["Midnight Calling", 26.0],
  ["Midnight Calling (Fly Amanita mix)", 15.7],
  ["If We Lose Our Way", 37.7],
  ["In Hale", 43.7],
  ["Warm Chill", 31.6],
  ["Music Use It", 28.1],
  ["Longevity", 23.9],
] as const;

// The two causes the scan review mockup's refused Adopt names, each with the server's sentence.
const TITLE_DISAGREES = "the title disagrees with the track at this disc and number";
const NO_TRACK_AT_NUMBER =
  "the album has no track at this disc and number, and none to relocate it to";
const MUSHROOM_JAZZ_SENTENCES = {
  title_disagrees: TITLE_DISAGREES,
  no_slot: NO_TRACK_AT_NUMBER,
} as const;

function mushroomJazzCause(i: number): keyof typeof MUSHROOM_JAZZ_SENTENCES {
  return i === MUSHROOM_JAZZ_TRACKS.length - 1 ? "no_slot" : "title_disagrees";
}

const MUSHROOM_JAZZ_FILES: Schemas["ReviewFileView"][] = MUSHROOM_JAZZ_TRACKS.map(
  ([title, mb], i) => ({
    name: `Mark Farina - Mushroom Jazz - ${String(i + 1).padStart(2, "0")} - ${title}.m4a`,
    size_bytes: Math.round(mb * MB),
    format: "M4A",
    tags: { album: "Mushroom Jazz", artist: "Mark Farina", disc: 1, track: i + 1, length_ms: null },
    refusal: mushroomJazzCause(i),
  }),
);

const MATCHES_ALL: Schemas["MatchWhy"] = { artist: "matches", title: "matches", year: "matches" };

function mockupAlbum(
  id: number,
  artist: string,
  album: string,
  year: number,
  score: number,
  file: Schemas["ReviewFileView"],
): { item: Schemas["ReviewItemView"]; files: Schemas["ReviewFilesView"] } {
  return {
    item: makeReviewItem({
      id,
      media_type: "music",
      path: `/music/${artist}/${album}`,
      parsed_guess: { artist, album },
      created_at: 1_762_990_000 + id,
      folder: { file_count: 1, size_bytes: file.size_bytes, formats: [file.format] },
      candidates: [
        makeReviewCandidate({
          id: `mbid:${id}:rg`,
          title: album.replace(/ \(.*\)$/, ""),
          artist,
          year,
          poster_url: null,
          release_type: "Album",
          score,
          why: MATCHES_ALL,
        }),
      ],
    }),
    files: { files: [file], more: 0 },
  };
}

// The scan review mockup's five folders, oldest first, each with its files: Mushroom Jazz refused today at 09:14 for its top candidate, then four one-file albums.
export function makeScanReviewMockup(nowMs: number): {
  page: Schemas["ReviewPage"];
  files: ReadonlyMap<number, Schemas["ReviewFilesView"]>;
} {
  const refusedAt = new Date(nowMs);
  refusedAt.setHours(9, 14, 0, 0);
  const mushroomJazz = makeReviewItem({
    id: 101,
    media_type: "music",
    path: "/music/Mark Farina/Mushroom Jazz (1996)",
    parsed_guess: { artist: "Mark Farina", album: "Mushroom Jazz", album_year: 1996 },
    created_at: 1_762_990_000,
    folder: {
      file_count: MUSHROOM_JAZZ_FILES.length,
      size_bytes: MUSHROOM_JAZZ_FILES.reduce((sum, file) => sum + file.size_bytes, 0),
      formats: ["M4A"],
    },
    candidates: [
      makeReviewCandidate({
        id: "mbid:farina:mj1",
        title: "Mushroom Jazz",
        artist: "Mark Farina",
        year: 1996,
        poster_url: null,
        release_type: "Album",
        score: 0.92,
        why: MATCHES_ALL,
      }),
      makeReviewCandidate({
        id: "mbid:farina:mj2",
        title: "Mushroom Jazz 2",
        artist: "Mark Farina",
        year: 1998,
        poster_url: null,
        release_type: "Album",
        score: 0.41,
        why: { artist: "matches", title: "differs", year: "differs" },
      }),
    ],
    last_refusal: {
      candidate_id: "mbid:farina:mj1",
      message:
        "no file in the folder was recorded on the chosen album: " +
        `${TITLE_DISAGREES} (11 files): "${MUSHROOM_JAZZ_FILES[0]?.name ?? ""}", ` +
        `"${MUSHROOM_JAZZ_FILES[1]?.name ?? ""}", "${MUSHROOM_JAZZ_FILES[2]?.name ?? ""}" and 8 more; ` +
        `${NO_TRACK_AT_NUMBER} (1 file): "${MUSHROOM_JAZZ_FILES[11]?.name ?? ""}"`,
      refused_at: Math.floor(refusedAt.getTime() / 1000),
      files: MUSHROOM_JAZZ_FILES.map((file, i) => {
        const cause = mushroomJazzCause(i);
        return { file: file.name, reason: MUSHROOM_JAZZ_SENTENCES[cause], cause };
      }),
      retryable: false,
    },
  });
  const albums = [
    mockupAlbum(213, "Electro Deluxe", "Home", 2013, 0.94, {
      name: "Electro Deluxe - Devil (20Syl Remix) [Bonus Track].mp3",
      size_bytes: 9_508_321,
      format: "MP3",
      tags: { album: "Home", artist: "20syl", disc: 2, track: 2, length_ms: null },
      refusal: null,
    }),
    mockupAlbum(214, "Gregory Porter", "Liquid Spirit", 2013, 0.96, {
      name: "Gregory Porter - Liquid Spirit (20syl Remix).mp3",
      size_bytes: 8_371_361,
      format: "MP3",
      tags: {
        album: "Liquid Spirit",
        artist: "Gregory Porter",
        disc: 1,
        track: 18,
        length_ms: 208_000,
      },
      refusal: null,
    }),
    mockupAlbum(215, "Grödash", "Crème 2 la crème (Summertape)", 2014, 0.88, {
      name: "Grödash - Crème 2 la crème.mp3",
      size_bytes: 9_706_189,
      format: "MP3",
      tags: { album: "Crème 2 la crème", artist: "Grödash", disc: 1, track: 1, length_ms: 194_000 },
      refusal: null,
    }),
    mockupAlbum(221, "Yael Naïm", "Older", 2015, 0.95, {
      name: "Yael Naïm - Older.mp3",
      size_bytes: 7_134_451,
      format: "MP3",
      tags: { album: "Older", artist: "Yael Naïm", disc: 1, track: 1, length_ms: 236_000 },
      refusal: null,
    }),
  ];
  const files = new Map<number, Schemas["ReviewFilesView"]>([
    [mushroomJazz.id, { files: MUSHROOM_JAZZ_FILES, more: 0 }],
    ...albums.map(({ item, files: listed }) => [item.id, listed] as const),
  ]);
  return {
    page: makeReviewPage({
      items: [mushroomJazz, ...albums.map(({ item }) => item)],
      limit: 200,
    }),
    files,
  };
}

// The R3-05 running scan: movies and series wait on a TMDB key while music scans.
export function makeScanRunningMockup(): Schemas["ScanStatusView"] {
  return {
    state: "running",
    total_seen: 1312,
    confident: 1288,
    needs_review: 19,
    no_match: 5,
    deferred: 14,
    waiting_on: "a TMDB API key",
    started_at: 1_763_052_420,
    finished_at: null,
    error: null,
    updated_at: 1_763_052_780,
    roots: [
      {
        path: "/movies",
        media_type: "movies",
        walk: { phase: "waiting", waiting_for: "tmdb_api_key" },
        done: 0,
        total: 49,
      },
      {
        path: "/tv",
        media_type: "tv",
        walk: { phase: "waiting", waiting_for: "tmdb_api_key" },
        done: 0,
        total: 50,
      },
      { path: "/music", media_type: "music", walk: { phase: "scanning" }, done: 1312, total: 3101 },
    ],
  };
}

export function makeScanIdle(): Schemas["ScanStatusView"] {
  return {
    state: "completed",
    total_seen: 223,
    confident: 78,
    needs_review: 5,
    no_match: 0,
    deferred: 0,
    roots: [],
  };
}

const TERABYTE = 1_000_000_000_000;

export function makeArrived(overrides: Partial<HomeView["arrived"]> = {}): HomeView["arrived"] {
  return { movies: [], series: [], albums: 0, ...overrides };
}

// The drawn week: two movies, eleven episodes of four series and 30 albums.
export function makeArrivedMockup(now: Date): HomeView["arrived"] {
  const movie = (id: number, title: string) => ({
    id,
    title,
    poster_url: null,
    arrived_at: unixDaysFrom(now, -4),
  });
  const series = (id: number, title: string, episodes: ArrivedSeries["episodes"]) => ({
    id,
    title,
    poster_url: null,
    episodes,
  });
  return {
    movies: [movie(42, "Dune"), movie(43, "Dune: Part Two")],
    series: [
      series(52, "The Promised Land", { kind: "several", count: 8 }),
      series(13, "MobLand", { kind: "one", id: 13_210, season_number: 2, number: 10 }),
      series(12, "Tulsa King", { kind: "one", id: 12_410, season_number: 4, number: 10 }),
      series(47, "12 12 12", { kind: "one", id: 47_107, season_number: 1, number: 7 }),
    ],
    albums: 30,
  };
}

// A Home with no condition and nothing new, over the Home mockups' library.
export function makeHomeView(overrides: Partial<HomeView> = {}): HomeView {
  return {
    attention: {
      clients_not_answering: [],
      root_folders_unusable: [],
      setup_gaps: [],
      source_sitting_out: [],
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

// Every condition but a silent client, the scan, a lost root folder and a setup gap at once: four Needs you rows and three Library lines.
export const HOME_MOCKUP_ATTENTION: HomeView["attention"] = {
  clients_not_answering: [],
  root_folders_unusable: [],
  setup_gaps: [],
  source_sitting_out: [
    {
      indexer_id: 4,
      name: "MixtapeTorrent",
      cause: "timed_out",
      since: 1_762_300_000,
      until: 1_762_307_200,
      timeouts_in_a_row: 12,
    },
  ],
  review_pending: {
    count: 5,
    labels: ["Mushroom Jazz", "Home", "Liquid Spirit", "Crème 2 la crème (Summertape)", "Older"],
    this_scan: 0,
    decided_since_scan: 12,
  },
  scan_waiting: null,
  grabs_stuck: {
    count: 3,
    clients: ["slskd"],
    kinds: ["album", "album", "album"],
    never_moved: true,
  },
  hardlinks_unavailable: [{ root_folder_id: 3, path: "/music", clients: ["qBittorrent"] }],
  movies_missing: { count: 12, in_cinemas: 5, waiting_for_release: 3 },
  albums_missing: { count: 194 },
  titles_got_nothing: { count: 37 },
};

export function makeHomeMockup(): HomeView {
  return makeHomeView({
    attention: HOME_MOCKUP_ATTENTION,
    settings_health: { failing_sources: 1, failing_clients: 0 },
  });
}

// A drawn artist: album count, monitored albums, and missing albums among them.
type MockupArtist = readonly [name: string, albums: number, monitored: number, missing: number];

// The 02-music-artists rows, in the order the mockup draws them.
const MOCKUP_ARTISTS: readonly MockupArtist[] = [
  ["The 2 Bears", 8, 8, 1],
  ["20syl", 7, 7, 0],
  ["6th Borough Project", 3, 0, 0],
  ["Actraiser", 3, 0, 0],
  ["Adam F", 3, 0, 0],
  ["Akshin Alizadeh", 3, 0, 0],
  ["Alaska & Paradox", 2, 0, 0],
  ["All Good Funk Alliance", 3, 0, 0],
  ["The Allergies", 10, 0, 0],
  ["Alligatorz", 1, 1, 0],
  ["AllttA", 16, 16, 0],
  ["Andy Caldwell", 4, 4, 0],
  ["Aquanote", 1, 1, 0],
  ["Aquarius", 2, 2, 0],
  ["Art Department", 3, 3, 0],
  ["Artemis", 3, 3, 0],
  ["ARTEMIS", 4, 0, 0],
  ["Axel Boman", 4, 0, 0],
  ["Azari & III", 3, 3, 0],
  // The 02-music-missing groups. 194 missing albums across 106 artists leave room for
  // only 94 in the six drawn groups, so the smaller ones hold fewer than drawn.
  ["Sun Ra", 60, 41, 41],
  ["Blu", 35, 28, 28],
  ["Johnny Clarke", 12, 9, 9],
  ["Paco Moreno", 8, 6, 6],
  ["Little Feat", 14, 5, 5],
  ["Röyksopp", 9, 5, 5],
];

// The drawn missing albums, by title.
const MOCKUP_MISSING: Readonly<Record<string, readonly string[]>> = {
  "Sun Ra": ["Astro Black", "Lanquidity", "Space Is the Place"],
  Blu: ["Afrika", "Bad News", "Good to Be Home"],
  "Johnny Clarke": ["Authorized Version", "None Shall Escape"],
  "Paco Moreno": ["No Problemo", "Tom Selleck"],
  "Little Feat": ["Dixie Chicken", "Feats Don't Fail Me Now"],
  Röyksopp: ["Junior", "Melody A.M.", "The Understanding"],
};

const FILLER_WORDS = [
  "Bassline",
  "Cassette",
  "Delta",
  "Echo",
  "Folk",
  "Groove",
  "Harbor",
  "Indigo",
  "Jade",
  "Kinetic",
  "Lumen",
  "Motif",
  "Nova",
  "Orbit",
  "Pulse",
  "Quartz",
  "Rhythm",
  "Static",
  "Tempo",
  "Unison",
  "Velvet",
  "Wave",
  "Xylo",
  "Yard",
  "Zenith",
] as const;
const FILLER_KINDS = ["Ensemble", "Collective", "Quartet", "Trio", "Orchestra", "Club"] as const;

// 409 artists: 280 monitored (106 of them missing an album), 129 not; 2,539
// albums: 698 monitored, 194 of them missing.
const FILLER_MISSING = 99;
const FILLER_COMPLETE = 165;
const FILLER_UNMONITORED = 120;
const FILLER_UNMONITORED_ALBUMS = 8;
const FILLER_EXTRA_ALBUMS = 802;
const FILLER_EXTRA_MONITORED = 28;

function fillerName(i: number): string {
  const word = FILLER_WORDS[i % FILLER_WORDS.length] ?? "";
  const kind = FILLER_KINDS[Math.floor(i / FILLER_WORDS.length) % FILLER_KINDS.length] ?? "";
  const round = Math.floor(i / (FILLER_WORDS.length * FILLER_KINDS.length));
  return round === 0 ? `${word} ${kind}` : `${word} ${kind} ${round + 1}`;
}

function fillerArtists(): MockupArtist[] {
  const monitored = FILLER_MISSING + FILLER_COMPLETE;
  const extra = (i: number) =>
    Math.floor(FILLER_EXTRA_ALBUMS / monitored) + (i < FILLER_EXTRA_ALBUMS % monitored ? 1 : 0);
  return [
    ...Array.from({ length: monitored }, (_, i): MockupArtist => {
      const kept = 2 + (i < FILLER_EXTRA_MONITORED ? 1 : 0);
      return [fillerName(i), kept + extra(i), kept, i < FILLER_MISSING ? 1 : 0];
    }),
    ...Array.from({ length: FILLER_UNMONITORED }, (_, i): MockupArtist => [
      fillerName(monitored + i),
      FILLER_UNMONITORED_ALBUMS,
      0,
      0,
    ]),
  ];
}

// The 02 music mockups' library: 409 artists (Missing 106, Monitored 280, Not monitored 129) and 2,539 albums (Missing 194 across 106 artists), with the drawn artist rows and missing groups. A monitored artist holds its monitored albums but the missing ones; one not monitored holds all but one of its albums, every fourth such artist one of them in part.
export function makeMusicMockup(): ArtistView[] {
  return [...MOCKUP_ARTISTS, ...fillerArtists()].map(([name, count, monitored, missing], i) => {
    const id = i + 1;
    const drawn = MOCKUP_MISSING[name] ?? [];
    const held = monitored > 0 ? monitored - missing : count - 1;
    return makeArtist({
      id,
      name,
      sort_name: name.replace(/^The /, ""),
      mb_id: null,
      album_count: count,
      monitored_album_count: monitored,
      held_album_count: held,
      complete_album_count: monitored > 0 || i % 4 > 0 ? held : held - 1,
      missing_albums: Array.from({ length: missing }, (_, j) => ({
        id: id * 100 + j,
        title: drawn[j] ?? `${name} LP ${j + 1}`,
        missing_tracks: 1 + (j % 12),
      })),
      monitored: monitored > 0,
      state: missing > 0 ? "missing" : "available",
    });
  });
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

const DAY_SECS = 86_400;
const MEGABYTE = 1_000_000;

function unixDaysFrom(now: Date, days: number): number {
  return Math.floor(now.getTime() / 1000) + days * DAY_SECS;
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

function downloadingMockup(): QueueItemView[] {
  return [
    makeQueueItem({
      id: "q-lanquidity",
      name: "Sun Ra - Lanquidity (1978) [FLAC]",
      client: "slskd",
      title: "Lanquidity",
      artist: "Sun Ra",
      album_id: 501,
      artist_id: 51,
      state: { kind: "downloading" },
      progress: 0.6,
      downloaded_bytes: 284 * MEGABYTE,
      size_bytes: 471 * MEGABYTE,
      speed_bytes_per_sec: 1.2 * MEGABYTE,
      eta_secs: 180,
    }),
    makeQueueItem({
      id: "q-none-shall-escape",
      name: "Johnny Clarke - None Shall Escape (1975) FLAC",
      client: "qBittorrent",
      title: "None Shall Escape",
      artist: "Johnny Clarke",
      album_id: 502,
      artist_id: 52,
      state: { kind: "downloading" },
      progress: 0.63,
      downloaded_bytes: 412 * MEGABYTE,
      size_bytes: 655 * MEGABYTE,
      speed_bytes_per_sec: 2.1 * MEGABYTE,
      eta_secs: 120,
    }),
  ];
}

const STUCK_MOCKUP = [
  { id: 701, artist: "Jeff Mills and Rafael Leafar", album: "The Override Switch", days: 4 },
  { id: 702, artist: "Roni Size and Reprazent", album: "In the Møde", days: 5 },
  { id: 703, artist: "Matthew Dear", album: "Asa Breed", days: 4 },
] as const;

// The R2-08 mockup's queue: two downloads in flight and the three stuck grabs, still listed by slskd.
export function makeDownloadsQueueMockup(): QueueItemView[] {
  return [
    ...downloadingMockup(),
    ...STUCK_MOCKUP.map(({ id, artist, album }) =>
      makeQueueItem({
        id: `q-${id}`,
        name: `${artist} - ${album}`,
        client: "slskd",
        title: album,
        artist,
        album_id: id,
        state: { kind: "downloading" },
        size_bytes: 300 * MEGABYTE,
      }),
    ),
  ];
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

// The R2-08 mockup's stuck grabs, `now` being the day it was drawn, and the titles that got nothing.
export function makeDownloadsMockup(now: Date): DownloadsView {
  return {
    stuck: STUCK_MOCKUP.map(({ id, artist, album, days }) =>
      makeStuckGrab({
        grab_id: id,
        title: `${artist} - ${album}`,
        target: { kind: "album", id },
        client: "slskd",
        queue_id: `q-${id}`,
        grabbed_at: unixDaysFrom(now, -days),
      }),
    ),
    titles_got_nothing: 37,
  };
}

const NO_SONG = "the download holds no copy of the wanted track";
const REFUSED_BY_PEER =
  "download client reported an error: no file transferred: 5 rejected by the peer";

// The drawn History, newest first: every way a day ends, for each library.
export function makeHistoryMockup(now: Date): TitleDayView[] {
  const album = (artist: string, title: string, rest: Partial<TitleDayView>) =>
    makeTitleDay({ mediaType: "album", artist, title, ...rest });
  const on = (days: number) => dayKey(addDays(now, days));
  return [
    album("CASCADE", "MONSTER'S CAMP", { key: "h1", day: on(0), titleId: 31, count: 12 }),
    album("La Fine Équipe", "Just a Lil’ Beat, Vol. 1", {
      key: "h2",
      day: on(0),
      titleId: 32,
      count: 16,
    }),
    album("Mr. Scruff", "Mr. Scruff", {
      key: "h3",
      day: on(0),
      titleId: 33,
      outcome: "looking",
      count: 0,
      copies: 2,
      reasons: [
        { reason: NO_SONG, copies: 1 },
        { reason: "completed download imported no new files across repeated ticks", copies: 1 },
      ],
    }),
    album("La Fine Équipe", "Moral D'Acier", {
      key: "h4",
      day: on(0),
      titleId: 34,
      outcome: "looking",
      count: 0,
      copies: 1,
      reasons: [{ reason: REFUSED_BY_PEER, copies: 1 }],
    }),
    album("Nightmares on Wax", "The EXP Tapes 86–97: Volume 7", {
      key: "h5",
      day: on(-1),
      titleId: 35,
      copies: 1,
    }),
    makeTitleDay({
      key: "h6",
      day: on(-1),
      mediaType: "series",
      titleId: 36,
      episodeId: 361,
      title: "Tulsa King",
      seasonNumber: 4,
      episodeNumber: 4,
      episodeTitle: "Square One",
    }),
    makeTitleDay({
      key: "h7",
      day: on(-2),
      mediaType: "series",
      titleId: 37,
      title: "The Promised Land",
      count: 8,
    }),
    makeTitleDay({ key: "h8", day: on(-3), titleId: 38, title: "Dune", outcome: "upgraded" }),
    album("Furney", "Every Word", {
      key: "h9",
      day: on(-3),
      titleId: 39,
      outcome: "arrived_later",
      count: 0,
      copies: 2,
      reasons: [
        { reason: "download client reported an error: no file transferred", copies: 1 },
        { reason: NO_SONG, copies: 1 },
      ],
    }),
    album("Blu", "Afrika", {
      key: "h10",
      day: on(-4),
      titleId: 40,
      outcome: "got_nothing",
      count: 0,
      copies: 3,
      reasons: [{ reason: "stalled: no download progress within the stall TTL", copies: 3 }],
    }),
  ];
}

const MI_ALBUM_ID = 1064;
const MI_ARTIST_ID = 214;
const MI_ARTIST = "Roni Size / Reprazent";
const MI_TRACK_ID = 5000;
const MI_HELD_GRAB = 9101;
const MI_HELD_TITLE = "In the Møde";

// The R3-06 album's 18 tracks: number, title, length in seconds. Tracks 17 and 18 are missing.
const MI_TRACKS: readonly (readonly [number, string, number])[] = [
  [1, "Railing, Part 2", 389],
  ...Array.from({ length: 11 }, (_, i) => [i + 2, `Track ${i + 2}`, 300] as const),
  [13, "Dirty Beats", 341],
  [14, "Track 14", 300],
  [15, "Centre of the Storm", 458],
  [16, "Idi Banashapan", 252],
  [17, "Snapshot", 262],
  [18, "Play the Game", 110],
];

// The R3-06 mockup's album, "In the Møde": 16 of 18 tracks, 17 and 18 missing.
export function makeManualImportAlbum(): AlbumDetailView {
  return makeAlbumDetail({
    album: makeAlbum({
      id: MI_ALBUM_ID,
      artist_id: MI_ARTIST_ID,
      title: "In the Møde",
      released_at: "2000-10-09T00:00:00Z",
      track_count: 18,
      have_track_count: 16,
      state: "missing",
    }),
    artist_id: MI_ARTIST_ID,
    artist_name: MI_ARTIST,
    tracks: MI_TRACKS.map(([number, title, secs]) =>
      makeTrackView({
        id: MI_TRACK_ID + number,
        number,
        title,
        duration_ms: secs * 1000,
        has_file: number <= 16,
        state: number <= 16 ? "available" : "missing",
      }),
    ),
  });
}

// The R3-06 mockup's two downloads of "In the Møde", grabbed 5 and 3 days before `now`.
export function makeManualImportDownloads(now: Date): ManualImportDownloadView[] {
  return [
    {
      grab_id: MI_HELD_GRAB,
      release_title: MI_HELD_TITLE,
      client: "slskd",
      grabbed_at: unixDaysFrom(now, -5),
      file_count: 48,
      size_bytes: 1_600_000_000,
    },
    {
      grab_id: 9102,
      release_title: "(2000) In the Møde",
      client: "slskd",
      grabbed_at: unixDaysFrom(now, -3),
      file_count: 16,
      size_bytes: 518_000_000,
    },
  ];
}

type MiPlacement = ManualImportFileView["placement"];

// The R3-06 mockup's first download: three copies of each song, 48 files. The copies of tracks 1 to 13 and of Centre of the Storm keep their tracks' files; Snapshot and Play the Game, tagged 15 and 16, fill the empty tracks 17 and 18 by title, the first copy proposed.
export function makeManualImportFiles(): ManualImportFileView[] {
  const songs: {
    tag: number;
    title: string;
    track: number;
    bytes: readonly [number, number, number];
  }[] = [
    ...MI_TRACKS.slice(0, 13).map(([number, title]) => ({
      tag: number,
      title,
      track: number,
      bytes: [33_100_000, 33_100_000, 34_600_000] as const,
    })),
    {
      tag: 14,
      title: "Centre of the Storm",
      track: 15,
      bytes: [52_400_000, 52_400_000, 55_000_000],
    },
    { tag: 15, title: "Snapshot", track: 17, bytes: [30_700_000, 30_700_000, 32_400_000] },
    { tag: 16, title: "Play the Game", track: 18, bytes: [13_100_000, 13_100_000, 14_200_000] },
  ];
  const padded = (n: number) => String(n).padStart(2, "0");
  const copies = songs.flatMap((song) => [
    {
      song,
      bytes: song.bytes[0],
      name: `${padded(song.tag)} Roni Size & Reprazent - ${song.title}.flac`,
    },
    {
      song,
      bytes: song.bytes[1],
      name: `${padded(song.tag)} Roni Size & Reprazent - ${song.title}_6392920848${padded(song.tag)}21332.flac`,
    },
    {
      song,
      bytes: song.bytes[2],
      name: `Roni Size + Reprazent - In the Møde - ${padded(song.tag)} - ${song.title}.flac`,
    },
  ]);
  copies.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  const proposed = new Set<number>();
  return copies.map(({ song, bytes, name }, index) => {
    const trackId = MI_TRACK_ID + song.track;
    let placement: MiPlacement;
    if (song.track <= 16) {
      placement = { kind: "keeps", track_id: trackId };
    } else if (proposed.has(trackId)) {
      placement = { kind: "also_fits", track_id: trackId };
    } else {
      proposed.add(trackId);
      placement = { kind: "fills", track_id: trackId, by: "title" };
    }
    return {
      index,
      token: `token-${index}`,
      name,
      size_bytes: bytes,
      title: song.title,
      disc: 1,
      track: song.tag,
      placement,
    };
  });
}

const GB = 1_000_000_000;

// The use fields of an indexer with no imported grab, no search and no run of failures.
export const NO_INDEXER_USE = {
  imported_count: 0,
  avg_search_ms: null,
  last_search_at: null,
  sit_out: null,
  download_client_id: null,
} as const;

// R2-05's indexer: the one that answered the season search.
export const PIRATE_BAY: IndexerView = {
  ...NO_INDEXER_USE,
  auth_kind: "none",
  categories: ["5000"],
  created_at: 1_700_000_000,
  enabled: true,
  has_secret: false,
  id: 1,
  kind: "the_pirate_bay",
  name: "The Pirate Bay",
  priority: 1,
  url: "https://tpb.example",
};

// R2-05 and R2-06's profile: HD English, which wants WEB-DL 1080p in English.
export const HD_ENGLISH: QualityProfileView = { ...QUALITY_PROFILE, cutoff: "WebDl1080p" };

// The R2-05 season 1 search: six packs ranked by the server, and two indexers that failed.
export function makeReleasePickerMockup(nowMs: number): ReleaseSearchView {
  const now = Math.floor(nowMs / 1000);
  const pack = (
    id: string,
    title: string,
    quality: string,
    gb: number,
    seeders: number,
    days: number,
    blocklisted = false,
  ): ReleaseView =>
    makeReleaseView({
      release_id: id,
      title,
      quality,
      size_bytes: Math.round(gb * GB),
      seeders,
      published_at: now - days * DAY_SECS,
      blocklisted,
      served_by: PIRATE_BAY.name,
      indexers: [PIRATE_BAY.name],
      download_url: `magnet:?xt=urn:btih:${id}`,
    });
  return makeReleaseSearch(
    [
      pack("flux", "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX", "WebDl1080p", 18.4, 214, 215),
      pack(
        "ntb",
        "MobLand.S01.COMPLETE.1080p.PMTP.WEB-DL.DDP5.1.H.264-NTb",
        "WebDl1080p",
        17.9,
        96,
        214,
      ),
      pack(
        "ethel",
        "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-ETHEL",
        "WebDl1080p",
        18.0,
        31,
        185,
        true,
      ),
      pack(
        "playweb",
        "MobLand.S01.REPACK.1080p.AMZN.WEB-DL.DDP5.1.H.264-playWEB",
        "WebDl1080p",
        18.1,
        9,
        3,
      ),
      pack(
        "kontrast",
        "MobLand.S01.1080p.WEBRip.x265.10bit.AAC5.1-KONTRAST",
        "WebDl1080p",
        6.1,
        141,
        155,
      ),
      pack("flux720", "MobLand.S01.720p.AMZN.WEB-DL.DDP5.1.H.264-FLUX", "WebDl720p", 9.2, 58, 216),
    ],
    [
      { indexer: "RuTracker", reason: "login failed (403)" },
      { indexer: "Internet Archive", reason: "timed out after 20 s" },
    ],
  );
}

// A drawn series row: title, network, seasons, files, episodes, missing, days to its next
// airing with that episode (none when nothing is announced), and its broadcast status.
type MockupSeriesRow = readonly [
  title: string,
  network: string,
  seasons: number,
  files: number,
  episodes: number,
  missing: number,
  next: readonly [days: number, season: number, episode: number] | null,
  status: "continuing" | "ended",
];

const SERIES_ROWS: readonly MockupSeriesRow[] = [
  ["MobLand", "Paramount+", 2, 4, 20, 3, [2, 2, 9], "continuing"],
  ["Tulsa King", "Paramount+", 4, 31, 38, 2, [2, 4, 5], "continuing"],
  ["The Altruists", "Netflix", 1, 6, 8, 0, [8, 1, 7], "continuing"],
  ["Blade Runner 2099", "Prime Video", 1, 2, 10, 0, [11, 1, 3], "continuing"],
  ["South Park", "Comedy Central", 29, 6, 333, 1, [14, 29, 6], "continuing"],
  ["The Rookie", "ABC", 9, 0, 2, 0, [20, 9, 3], "continuing"],
  ["Ahsoka", "Disney+", 2, 8, 16, 3, null, "continuing"],
  ["Neuromancer", "Apple TV", 1, 0, 10, 0, [24, 1, 1], "continuing"],
  ["A Knight of the Seven Kingdoms", "HBO", 1, 6, 6, 0, null, "continuing"],
  ["Alien: Earth", "FX", 1, 8, 8, 0, null, "continuing"],
  ["Andor", "Disney+", 2, 24, 24, 0, null, "ended"],
  ["Avatar: The Last Airbender", "Netflix", 2, 16, 16, 0, null, "continuing"],
];

// Beyond the drawn rows, so the lenses count All 43, Monitored 16 and Not monitored 27.
const MORE_MONITORED_SERIES = ["Severance", "Slow Horses", "The Bear", "Shrinking"] as const;
const UNMONITORED_SERIES = [
  "Abbott Elementary",
  "Barry",
  "Better Call Saul",
  "Black Mirror",
  "Bluey",
  "Bosch",
  "Breaking Bad",
  "Chernobyl",
  "Dark",
  "Fargo",
  "Fleabag",
  "Hacks",
  "Industry",
  "Mr. Robot",
  "Mindhunter",
  "Ozark",
  "Reservation Dogs",
  "Succession",
  "Ted Lasso",
  "The Americans",
  "The Expanse",
  "The Leftovers",
  "The Wire",
  "True Detective",
  "Twin Peaks",
  "Veep",
  "Yellowjackets",
] as const;

// The R2-03 series list: the drawn rows, then the rest of its 43 series; dates count from `now`.
export function makeSeriesListMockup(now: Date): SeriesView[] {
  const drawn = SERIES_ROWS.map(
    ([title, network, seasons, files, episodes, missing, next, status], i): SeriesView =>
      makeSeriesView({
        id: i + 1,
        title,
        network,
        status,
        year: 2025,
        tvdb_id: 400_000 + i,
        tmdb_id: 200_000 + i,
        season_count: seasons,
        downloaded_episodes: files,
        total_episodes: episodes,
        missing_episodes: missing,
        state: missing > 0 ? "missing" : next === null ? "available" : "upcoming",
        next_airing:
          next === null
            ? null
            : {
                at: localDay(now, { days: next[0], hours: 21 }),
                season_number: next[1],
                episode_number: next[2],
              },
        added_at: localDay(now, { days: -30 - i }),
      }),
  );
  const more = [...MORE_MONITORED_SERIES, ...UNMONITORED_SERIES].map((title, i) =>
    makeSeriesView({
      id: 100 + i,
      title,
      network: "Netflix",
      monitored: i < MORE_MONITORED_SERIES.length,
      year: 2015 + (i % 10),
      tvdb_id: 410_000 + i,
      tmdb_id: 210_000 + i,
      season_count: 1 + (i % 5),
      downloaded_episodes: 10,
      total_episodes: i === 0 ? 20 : 10,
      // Severance is the eighth series with an episode coming, past the drawn rows.
      state: i === 0 ? "upcoming" : "available",
      status: i === 0 ? "continuing" : "ended",
      next_airing:
        i === 0
          ? { at: localDay(now, { days: 40, hours: 21 }), season_number: 3, episode_number: 1 }
          : null,
      added_at: localDay(now, { days: -120 - i }),
    }),
  );
  return [...drawn, ...more];
}

// A drawn season 2 episode: title, days from now it aired (or airs), size in GB when filed.
type MockupEpisode = readonly [title: string, days: number, gb: number | null];

const MOBLAND_SEASON_2: readonly MockupEpisode[] = [
  ["I Wanna Be Your Dog", -54, null],
  ["Song 2", -47, null],
  ["Bonzo Goes to Bitburg", -40, null],
  ["Blank Curtain", -33, null],
  ["Birdland", -26, 2.9],
  ["A Different Corner", -19, 1.7],
  ["Ace of Spades", -12, 2.1],
  ["We Don't Talk Anymore", -5, 3.2],
  ["Nervous Breakdown", 2, null],
  ["Episode 10", 9, null],
];

// The drawn history's four rows (event, episode id, days ago, release or imported file, as
// served); 75 earlier ones follow.
const MOBLAND_HISTORY: readonly (readonly [string, number, number, string])[] = [
  [
    "imported",
    208,
    5,
    "/library/tv/MobLand/Season 02/MobLand - S02E08 - We Don't Talk Anymore WEBDL-1080p.mkv",
  ],
  ["grabbed", 208, 5, "MobLand S02E08 We Dont Talk Anymore 1080p AMZN WEB-DL DDP5 1 H 264-RAWR"],
  [
    "imported",
    207,
    11,
    "/library/tv/MobLand/Season 02/MobLand - S02E07 - Ace of Spades WEBDL-1080p.mkv",
  ],
  ["grabbed", 207, 11, "MobLand S02E07 Ace of Spades 1080P AMZN WEB-DL DDP5.1. X265 POOTLED"],
];

function mobLandSeason2(now: Date): EpisodeView[] {
  return MOBLAND_SEASON_2.map(([title, days, gb], i) => {
    const number = i + 1;
    const filed = gb !== null;
    return makeEpisodeView({
      id: 200 + number,
      series_id: 1,
      season_id: 2,
      number,
      title,
      aired_at: localDay(now, { days, hours: 21 }),
      monitored: days > 0,
      has_file: filed,
      size_bytes: filed ? Math.round(gb * GB) : null,
      quality: filed ? "WebDl1080p" : null,
      best_quality_reached: filed,
      removal:
        number <= 4
          ? {
              at: localDay(now, { days: days + 3 }),
              quality: number === 4 ? "WebDl1080p" : null,
              after_watching: true,
            }
          : null,
      state: filed ? "available" : days > 0 ? "upcoming" : "missing",
    });
  });
}

// The R2-04 series page, which R2-05 and R2-07 open over: MobLand's two seasons (season 1 searched next as a pack), its 20 episodes, one file per filed episode and 79 history rows; dates count from `now`.
export function makeMobLandMockup(now: Date = new Date()): {
  detail: SeriesDetailView;
  episodes: EpisodeView[];
  files: EpisodeFileView[];
  history: EpisodeHistoryView[];
} {
  const season1 = Array.from({ length: 10 }, (_, i) =>
    makeEpisodeView({
      id: 101 + i,
      series_id: 1,
      season_id: 1,
      number: i + 1,
      title: `Episode ${i + 1}`,
      aired_at: localDay(now, { days: -400 + 7 * i, hours: 21 }),
      monitored: i >= 7,
      state: "missing",
    }),
  );
  const season2 = mobLandSeason2(now);
  const detail = makeSeriesDetailView({
    series: makeSeriesView({
      title: "MobLand",
      year: 2025,
      network: "Paramount+",
      status: "continuing",
      tvdb_id: 448_501,
      tmdb_id: 247_718,
      path: "/library/tv/MobLand",
      season_count: 2,
      total_episodes: 20,
      downloaded_episodes: 4,
      missing_episodes: 3,
      next_airing: {
        at: localDay(now, { days: 2, hours: 21 }),
        season_number: 2,
        episode_number: 9,
      },
      state: "missing",
    }),
    new_seasons: { monitored: true, season_number: 3 },
    seasons: [
      makeSeasonDetailView({
        id: 1,
        number: 1,
        total_episodes: 10,
        downloaded_episodes: 0,
        state: "missing",
        pack_fallback: true,
      }),
      makeSeasonDetailView({
        id: 2,
        number: 2,
        total_episodes: 10,
        downloaded_episodes: 4,
        state: "upcoming",
      }),
    ],
  });
  const files = season2
    .filter((episode) => episode.has_file)
    .map((episode, i): EpisodeFileView => ({
      episode_ids: [episode.id],
      id: i + 1,
      imported_at: localDay(now, { days: -20 }),
      path: `/library/tv/MobLand/Season 02/MobLand - S02E0${episode.number} - ${episode.title ?? ""} WEBDL-1080p.mkv`,
      quality: "WebDl1080p",
      size_bytes: episode.size_bytes ?? 0,
    }));
  const drawn = MOBLAND_HISTORY.map(
    ([event, episodeId, daysAgo, release], i): EpisodeHistoryView => ({
      id: i + 1,
      episode_id: episodeId,
      event,
      created_at: localDay(now, { days: -daysAgo, hours: 4 }),
      quality: null,
      release_title: release,
    }),
  );
  const earlier = Array.from({ length: 75 }, (_, i): EpisodeHistoryView => ({
    id: 10 + i,
    episode_id: 201 + (i % 6),
    event: i % 2 === 0 ? "imported" : "grabbed",
    created_at: localDay(now, { days: -20 - i }),
    quality: "WebDl1080p",
    release_title: null,
  }));
  return { detail, episodes: [...season1, ...season2], files, history: [...drawn, ...earlier] };
}

// R2-06's library movie, The Odyssey, already held.
export function makeOdysseyMovie(): MovieView {
  return makeMovie({
    id: 4,
    title: "The Odyssey",
    year: 2026,
    tmdb_id: 1_084_242,
    state: "available",
    poster_url: null,
  });
}

// R2-06's TMDB answers for "odyssey": two movies, one of them held, and two series.
export function makeOdysseyCandidates(): {
  movies: MovieCandidateView[];
  series: SeriesCandidateView[];
} {
  const { id, tmdb_id } = makeOdysseyMovie();
  return {
    movies: [
      { title: "2001: A Space Odyssey", tmdb_id: 62, year: 1968, poster_url: null, library: null },
      { title: "The Odyssey", tmdb_id, year: 2026, poster_url: null, library: { id, held: true } },
    ],
    series: [
      { title: "The Odyssey", tmdb_id: 8_312, year: 1997, poster_url: null, library: null },
      { title: "Odyssey 5", tmdb_id: 4_589, year: 2002, poster_url: null, library: null },
    ],
  };
}

// R2-06's movie root folder.
export const LIBRARY_MOVIES: RootFolderView = {
  ...EMPTY_ROOT_FOLDER,
  created_at: 1_700_000_000,
  id: 1,
  media_type: "movies",
  path: "/library/movies",
};

// The R2-16 mockup's request queue, by status, and the users who asked.
export interface RequestsMockup {
  readonly users: UserView[];
  readonly pending: AdminRequestView[];
  readonly approved: AdminRequestView[];
  readonly completed: AdminRequestView[];
  readonly declined: AdminRequestView[];
}

const REQUEST_STATUSES = [
  "pending",
  "approved",
  "completed",
  "declined",
] as const satisfies readonly Exclude<keyof RequestsMockup, "users">[];

export type RequestListStatus = (typeof REQUEST_STATUSES)[number];

// Answers `GET /api/admin/requests` for each listed status; any other status gets a 400.
export function adminRequestsHandler(answer: (status: RequestListStatus) => Response) {
  return http.get("/api/admin/requests", ({ request }) => {
    const param = new URL(request.url).searchParams.get("status");
    const status = REQUEST_STATUSES.find((known) => known === param);
    return status === undefined ? apiError(400, "bad_request", "unknown status") : answer(status);
  });
}

const REQUEST_USERS: UserView[] = [
  {
    id: 1,
    username: "owner",
    role: "admin",
    auto_approve: true,
    api_key_count: 1,
    service_account: false,
  },
  {
    id: 2,
    username: "alex@example.com",
    role: "user",
    auto_approve: true,
    api_key_count: 0,
    service_account: false,
  },
  {
    id: 3,
    username: "sam@example.com",
    role: "user",
    auto_approve: false,
    api_key_count: 0,
    service_account: false,
  },
  {
    id: 4,
    username: "kim@example.com",
    role: "user",
    auto_approve: false,
    api_key_count: 0,
    service_account: false,
  },
];

const COMPLETED_MOCKUP = [
  ["movie", "Ali G: Who Iz I?", 2026, 2, 13, null],
  ["series", "MobLand", 2025, 3, 18, 2],
  ["series", "Alien: Earth", 2025, 4, 25, 1],
  ["series", "Avatar: The Last Airbender", 2024, 2, 32, 2],
  ["movie", "Sinners", 2025, 3, 40, null],
  ["movie", "Weapons", 2025, 4, 47, null],
  ["series", "Slow Horses", 2022, 2, 52, 5],
  ["movie", "The Long Walk", 2025, 3, 58, null],
  ["movie", "Bugonia", 2025, 4, 63, null],
  ["series", "Pluribus", 2025, 2, 70, 1],
  ["movie", "Frankenstein", 2025, 3, 77, null],
  ["movie", "Hamnet", 2025, 4, 84, null],
  ["series", "The Studio", 2025, 2, 91, 1],
  ["movie", "Marty Supreme", 2025, 3, 99, null],
  ["movie", "One Battle After Another", 2025, 4, 106, null],
  ["series", "Severance", 2022, 2, 118, 2],
  ["movie", "Train Dreams", 2025, 3, 125, null],
  ["movie", "Sentimental Value", 2025, 4, 133, null],
  ["series", "Task", 2025, 2, 140, 1],
  ["movie", "The Running Man", 2025, 3, 151, null],
  ["series", "Adolescence", 2025, 4, 162, 1],
] as const;

// The R2-16 mockup's requests at `now`: two waiting, six approved served out of their drawn order, 21 completed (12 movies, 9 series) and two declined.
export function makeRequestsMockup(now: Date): RequestsMockup {
  const nowSecs = Math.floor(now.getTime() / 1000);
  const iso = (days: number) => new Date((nowSecs + days * DAY_SECS) * 1000).toISOString();
  const request = (id: number, overrides: Partial<AdminRequestView>) =>
    makeAdminRequestView({
      id,
      poster_url: null,
      tmdb_id: 1000 + id,
      library_id: null,
      ...overrides,
    });
  const series = { kind: "series", tmdb_id: null } as const;
  const approved = (id: number, days: number, overrides: Partial<AdminRequestView>) =>
    request(id, {
      status: "approved",
      created_at: unixDaysFrom(now, -days - 1),
      decided_at: unixDaysFrom(now, -days),
      library_id: 100 + id,
      ...overrides,
    });
  return {
    users: REQUEST_USERS,
    pending: [
      request(1, {
        ...series,
        tvdb_id: 1,
        title: "The Altruists",
        year: 2026,
        requester_id: 3,
        created_at: nowSecs - 2 * 3600,
      }),
      request(2, {
        ...series,
        tvdb_id: 2,
        title: "Neuromancer",
        year: 2026,
        requester_id: 4,
        created_at: unixDaysFrom(now, -1),
      }),
    ],
    approved: [
      approved(8, 122, {
        title: "Untitled KPop Demon Hunters Sequel",
        year: now.getFullYear() + 3,
        requester_id: 4,
        progress: { kind: "waiting_for_release", release: null, on: null },
      }),
      approved(4, 16, {
        title: "Wildwood",
        year: 2026,
        requester_id: 2,
        progress: { kind: "downloading", progress: 0.62 },
      }),
      approved(7, 30, {
        title: "Street Fighter",
        year: now.getFullYear(),
        requester_id: 2,
        progress: { kind: "waiting_for_release", release: null, on: null },
      }),
      approved(3, 5, {
        title: "Klara and the Sun",
        year: 2026,
        requester_id: 3,
        progress: {
          kind: "searching",
          last_search_at: iso(-2),
          outcome: { reason: "no_results" },
        },
      }),
      approved(5, 3, {
        ...series,
        tvdb_id: 5,
        title: "Andor",
        year: 2022,
        requester_id: 4,
        progress: {
          kind: "episodes",
          ...makeEpisodesReady(12, 24),
          download_progress: null,
          complete_seasons: 1,
        },
      }),
      approved(6, 4, {
        title: "Wild Horse Nine",
        year: 2026,
        requester_id: 2,
        progress: { kind: "waiting_for_release", release: "digital", on: iso(18) },
      }),
    ],
    completed: COMPLETED_MOCKUP.map(([kind, title, year, requester, days, seasons], i) =>
      request(20 + i, {
        kind,
        ...(kind === "series" ? { tmdb_id: null, tvdb_id: 20 + i } : {}),
        title,
        year,
        requester_id: requester,
        status: "completed",
        created_at: unixDaysFrom(now, -days - 5),
        decided_at: unixDaysFrom(now, -days),
        library_id: 200 + i,
        progress:
          seasons === null
            ? { kind: "available", since: iso(-days) }
            : {
                kind: "episodes",
                ...makeEpisodesReady(8 * seasons, 8 * seasons),
                download_progress: null,
                complete_seasons: seasons,
              },
      }),
    ),
    declined: [
      request(50, {
        title: "Mufasa: The Lion King",
        year: 2024,
        requester_id: 3,
        status: "declined",
        created_at: unixDaysFrom(now, -10),
        decided_at: unixDaysFrom(now, -9),
        decline_reason: "We have it on another service",
      }),
      request(51, {
        ...series,
        tvdb_id: 51,
        title: "Big Mouth",
        year: 2017,
        requester_id: 4,
        status: "declined",
        created_at: unixDaysFrom(now, -21),
        decided_at: unixDaysFrom(now, -20),
      }),
    ],
  };
}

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

const BEARS_ID = 1;
const BEARS = "The 2 Bears";
const LOOK_AROUND_ID = 105;

// A drawn release: title, type, year, tracks, tracks with a file.
type MockupRelease = readonly [
  title: string,
  type: string,
  year: number,
  tracks: number,
  have: number,
];

const BEARS_RELEASES: readonly MockupRelease[] = [
  ["Be Strong", "Album", 2012, 24, 24],
  ["The Night Is Young", "Album", 2014, 12, 12],
  ["Curious Nature Remixes", "Ep", 2011, 5, 5],
  ["Be Strong (Remixes)", "Ep", 2012, 3, 3],
  ["The Todd Terry Mixes", "Ep", 2012, 4, 4],
  ["Take a Look Around (Remixes)", "Single", 2012, 5, 4],
  ["Warm & Easy", "Single", 2012, 5, 5],
  ["Angel (Touch Me)", "Single", 2014, 5, 5],
];

const BEARS_BIO =
  'The 2 Bears are a British musical duo formed in 2009, composed of Joe Goddard and Raf Rundell. The duo produces original material amalgamating various styles, including 2-step, house, and soul, and also hosts a radio show on Ministry of Sound Radio entitled Follow the Bears. Critics offer various descriptions of The 2 Bears\' sound, including "pop-hip-house", "liquid-bmore-house-step" and "rave-garage".';

const BEARS_LOOK_AROUND_RELEASE = "The 2 Bears - Take a Look Around (Remixes) [2012] [MP3 320]";

function historyLine(
  albumId: number,
  event: string,
  release: string | null,
  tracks: number,
  daysAgo: number,
): HistoryLineView {
  return {
    album_id: albumId,
    event,
    release_title: release,
    note: null,
    track_count: tracks,
    at: new Date(Date.now() - daysAgo * DAY_SECS * 1000).toISOString(),
  };
}

// The 03 artist mockup: The 2 Bears, 8 releases, 7 complete, one single missing a track, and its History lines of the last weeks.
export function makeArtistPageMockup(): ArtistDetailView {
  const albums = BEARS_RELEASES.map(([title, type, year, tracks, have], i) =>
    makeAlbum({
      id: 100 + i,
      artist_id: BEARS_ID,
      title,
      release_type: type,
      released_at: `${year}-06-01T00:00:00Z`,
      track_count: tracks,
      have_track_count: have,
      state: have < tracks ? "missing" : "available",
    }),
  );
  return makeArtistDetail({
    artist: makeArtist({
      id: BEARS_ID,
      name: BEARS,
      sort_name: "2 Bears",
      album_count: albums.length,
      monitored_album_count: albums.length,
      state: "missing",
      path: "/music/The 2 Bears",
    }),
    albums,
    complete_album_count: 7,
    track_total: 63,
    genres: ["House"],
    country: "GB",
    history: [
      historyLine(LOOK_AROUND_ID, "imported", null, 4, 2),
      historyLine(LOOK_AROUND_ID, "grabbed", BEARS_LOOK_AROUND_RELEASE, 5, 2.1),
      historyLine(100, "imported", null, 24, 40),
      historyLine(100, "failed", "The 2 Bears - Be Strong (2012) FLAC", 24, 43),
    ],
    bio: BEARS_BIO,
    bio_source_url: "https://en.wikipedia.org/wiki/The_2_Bears",
  });
}

// A drawn track: title, length in seconds, size in bytes (none for the missing track 1).
type MockupTrack = readonly [title: string, secs: number, bytes: number | null];

const LOOK_AROUND_TRACKS: readonly MockupTrack[] = [
  ["Take a Look Around", 316, null],
  ["Take a Look Around (The 2 Bears vs. House of House remix)", 415, 16_800_000],
  ["Take a Look Around (The Wild Geese Swedger dub)", 430, 17_500_000],
  ["Take a Look Around (The Wild Geese Totally Swedged Out)", 410, 16_600_000],
  ["Take a Look Around (Caze Nove mix)", 400, 16_200_000],
];

const LOOK_AROUND_FOLDER = "/music/The 2 Bears/Take a Look Around (Remixes) (2012)";

// The 03 album mockup: Take a Look Around (Remixes), 4 of 5 tracks with an MP3 each, track 1 missing; its files, and the history and last search `now` dates.
export function makeAlbumPageMockup(now: Date): {
  detail: AlbumDetailView;
  files: TrackFileView[];
  acquisition: AcquisitionStatusView;
} {
  const tracks = LOOK_AROUND_TRACKS.map(([title, secs, bytes], i) =>
    makeTrackView({
      id: 500 + i,
      number: i + 1,
      title,
      duration_ms: secs * 1000,
      has_file: bytes !== null,
      state: bytes === null ? "missing" : "available",
    }),
  );
  const imported = new Date(now.getTime() - 270 * DAY_SECS * 1000).toISOString();
  const searched = new Date(now.getTime() - 6 * DAY_SECS * 1000).toISOString();
  const files = LOOK_AROUND_TRACKS.flatMap(([title, , bytes], i) =>
    bytes === null
      ? []
      : [
          {
            id: 900 + i,
            track_id: 500 + i,
            track_number: i + 1,
            track_title: title,
            path: `${LOOK_AROUND_FOLDER}/0${i + 1} - ${title}.mp3`,
            size_bytes: bytes,
            quality: "Mp3_320",
            imported_at: imported,
            grabbed_alone: false,
          },
        ],
  );
  const history: HistoryLineView[] = [
    {
      album_id: LOOK_AROUND_ID,
      event: "imported",
      release_title: null,
      note: null,
      track_count: files.length,
      at: imported,
    },
  ];
  const album = makeArtistPageMockup().albums[LOOK_AROUND_ID - 100];
  return {
    detail: makeAlbumDetail({
      album: { ...makeAlbum(), ...album, id: LOOK_AROUND_ID },
      artist_id: BEARS_ID,
      artist_name: BEARS,
      tracks,
      history,
      files: makeTrackFileAggregate({
        track_file_count: files.length,
        quality: "Mp3_320",
        total_size_bytes: files.reduce((sum, file) => sum + file.size_bytes, 0),
        latest_imported_at: imported,
      }),
    }),
    files,
    acquisition: makeAcquisitionStatus({
      last_search_at: searched,
      next_search_at: new Date(now.getTime() + DAY_SECS * 1000).toISOString(),
      search_tier: "daily",
      last_outcome: { since: searched, season_pack: false, result: { reason: "no_results" } },
    }),
  };
}

// R2-17's requester, drawn by the initial "O".
export const PORTAL_USER: MeResponse = makeMeResponse({ id: 4, username: "owen" });

// R2-17's trending movies, each in the state the Browse grid draws under it.
export function makePortalTrendingMovies(): MovieCardView[] {
  const movie = (overrides: Partial<MovieCardView>) =>
    makeMovieCard({ poster_url: null, requestable: false, year: 2026, ...overrides });
  return [
    movie({ tmdb_id: 101, title: "Wild Horse Nine", state: "requested", requested_by_me: true }),
    movie({ tmdb_id: 102, title: "Wildwood", state: "downloading", download_progress: 0.62 }),
    movie({ tmdb_id: 103, title: "Ali G: Who Iz I?", state: "have" }),
    movie({ tmdb_id: 104, title: "Klara and the Sun", state: "requested" }),
  ];
}

// R2-17's trending series, each in the state the Browse grid draws under it.
export function makePortalTrendingSeries(): SeriesCardView[] {
  const series = (overrides: Partial<SeriesCardView>) =>
    makeSeriesCard({ poster_url: null, requestable: false, ...overrides });
  return [
    series({
      tvdb_id: 201,
      tmdb_id: 301,
      title: "MobLand",
      year: 2025,
      state: "partial",
      episodes: makeEpisodesReady(8, 9),
    }),
    series({
      tvdb_id: 202,
      tmdb_id: 302,
      title: "Alien: Earth",
      year: 2025,
      state: "have",
      episodes: makeEpisodesReady(8, 8),
    }),
    series({ tvdb_id: 203, tmdb_id: 303, title: "The Altruists", year: 2026, state: "requested" }),
    series({
      tvdb_id: 204,
      tmdb_id: 304,
      title: "The Rookie",
      year: 2018,
      state: "missing",
      requestable: true,
    }),
    series({
      tvdb_id: 205,
      tmdb_id: 305,
      title: "Blade Runner 2099",
      year: 2026,
      state: "missing",
      requestable: true,
    }),
    series({
      tvdb_id: 206,
      tmdb_id: 306,
      title: "Andor",
      year: 2022,
      state: "downloading",
      download_progress: 0.18,
    }),
    series({
      tvdb_id: 207,
      tmdb_id: 307,
      title: "Tulsa King",
      year: 2022,
      state: "have",
      episodes: makeEpisodesReady(29, 29),
    }),
    series({ tvdb_id: 208, tmdb_id: 308, title: "Neuromancer", year: 2026, state: "requested" }),
  ];
}

const ROOKIE_EPISODES = [20, 20, 14, 22, 22, 10, 18, 9];

// R2-17's title page: The Rookie, not in the library, eight seasons and 135 episodes.
export function makeRookieDetail(
  overrides: Partial<SeriesBrowseDetailView> = {},
): SeriesBrowseDetailView {
  return makeSeriesBrowseDetail({
    tvdb_id: 204,
    tmdb_id: 304,
    title: "The Rookie",
    year: 2018,
    network: "ABC",
    genres: ["Drama", "Crime"],
    overview:
      "At 40, John Nolan joins the LAPD as its oldest rookie, and his new bosses expect him to wash out.",
    poster_url: null,
    backdrop_url: null,
    status: "continuing",
    season_states: [
      {
        number: 0,
        episode_count: 4,
        episodes: null,
        requested: false,
        wanted: false,
        requestable: true,
      },
      ...ROOKIE_EPISODES.map((episodes, index) => ({
        number: index + 1,
        episode_count: episodes,
        episodes: null,
        requested: false,
        wanted: false,
        requestable: true,
      })),
    ],
    season_count: 8,
    episode_count: 135,
    ...overrides,
  });
}

// R2-17's My requests: three on the way, two in the library.
export function makePortalRequests(): RequestView[] {
  const request = (overrides: Partial<RequestView>) =>
    makeRequestView({ poster_url: null, year: 2026, status: "approved", ...overrides });
  return [
    request({
      id: 11,
      title: "Wildwood",
      tmdb_id: 102,
      created_at: 1_762_600_000,
      progress: { kind: "downloading", progress: 0.62 },
    }),
    request({
      id: 12,
      title: "Wild Horse Nine",
      tmdb_id: 101,
      created_at: 1_762_500_000,
      progress: { kind: "waiting_for_release", release: "digital", on: "2026-12-03T00:00:00Z" },
    }),
    request({
      id: 13,
      title: "Street Fighter",
      tmdb_id: 105,
      created_at: 1_762_400_000,
      progress: { kind: "waiting_for_release", release: null, on: null },
    }),
    request({
      id: 14,
      title: "Ali G: Who Iz I?",
      tmdb_id: 103,
      status: "completed",
      created_at: 1_761_000_000,
      progress: { kind: "available", since: "2026-11-02T10:00:00Z" },
    }),
    request({
      id: 15,
      kind: "series",
      title: "Avatar: The Last Airbender",
      year: 2024,
      tmdb_id: null,
      tvdb_id: 209,
      status: "completed",
      created_at: 1_760_000_000,
      progress: { kind: "episodes", ...makeEpisodesReady(16, 16), download_progress: null },
    }),
  ];
}
