import type {
  ActivityKindView,
  AlbumListFilters,
  ArtistListFilters,
  CalendarRange,
  MovieListFilters,
  SeriesListFilters,
} from "@/lib/api";

interface ReleaseQuery {
  text: string;
  category?: string;
  indexers?: readonly string[];
}

/** A connection Settings › Media servers probes. */
export type ConnectionTarget = "plex" | "jellyfin" | "tmdb" | "musicbrainz";

export const queryKeys = {
  me: () => ["me"] as const,
  mySessions: () => ["my-sessions"] as const,
  version: () => ["version"] as const,
  bootstrapStatus: () => ["bootstrap-status"] as const,
  users: () => ["users"] as const,
  userKeys: (id: number) => ["user-keys", id] as const,
  home: () => ["home"] as const,
  downloads: () => ["downloads"] as const,
  activityAll: () => ["activity"] as const,
  activity: (kinds: readonly ActivityKindView[]) => ["activity", kinds.join(",")] as const,
  queue: () => ["queue"] as const,
  blocklist: () => ["blocklist"] as const,
  indexers: () => ["indexers"] as const,
  downloadClients: () => ["download-clients"] as const,
  webhooks: () => ["webhooks"] as const,
  cleanupSettings: () => ["cleanup-settings"] as const,
  cleanupRuns: () => ["cleanup-runs"] as const,
  manualCleanupRun: () => ["manual-cleanup-run"] as const,
  cleanupAccounts: () => ["cleanup-accounts"] as const,
  downloadSettings: () => ["download-settings"] as const,
  cutoffPreview: () => ["download-settings", "cutoff-preview"] as const,
  metadataSettings: () => ["metadata-settings"] as const,
  plexSettings: () => ["plex-settings"] as const,
  jellyfinSettings: () => ["jellyfin-settings"] as const,
  connectionChecks: () => ["connection-check"] as const,
  connectionCheck: (target: ConnectionTarget, saved: object) =>
    ["connection-check", target, saved] as const,
  reconcileSettings: () => ["reconcile-settings"] as const,
  webhooksSettings: () => ["webhooks-settings"] as const,
  browseSettings: () => ["browse-settings"] as const,
  securityStatus: () => ["security-status"] as const,
  setupStatus: () => ["setup-status"] as const,
  scanStatus: () => ["scan-status"] as const,
  scanReview: () => ["scan-review"] as const,
  scanReviewItem: (id: number) => ["scan-review", id, "row"] as const,
  scanReviewFiles: (id: number) => ["scan-review", id, "files"] as const,

  paletteLibraryMovies: (query: string) => ["palette", "library", "movies", query] as const,
  paletteLibrarySeries: (query: string) => ["palette", "library", "series", query] as const,
  paletteLibraryArtists: (query: string) => ["palette", "library", "artists", query] as const,
  paletteLibraryAlbums: (query: string) => ["palette", "library", "albums", query] as const,

  moviesAll: () => ["movies"] as const,
  movies: (filters: MovieListFilters) => ["movies", filters] as const,
  movie: (id: number) => ["movies", id] as const,
  movieHistory: (id: number) => ["movies", id, "history"] as const,
  movieFiles: (id: number) => ["movies", id, "files"] as const,
  movieAcquisition: (id: number) => ["movies", id, "acquisition"] as const,
  movieLookup: (query: string, year: number | undefined) =>
    ["movie-lookup", query, year ?? ""] as const,

  seriesAll: () => ["series"] as const,
  seriesList: (filters: SeriesListFilters) => ["series", filters] as const,
  series: (id: number) => ["series", id] as const,
  seriesEpisodes: (id: number) => ["series", id, "episodes"] as const,
  seriesHistory: (id: number) => ["series", id, "history"] as const,
  seriesOwnedFiles: (id: number) => ["series", id, "owned-files"] as const,
  episodeFiles: (seriesId: number, episodeId: number) =>
    ["series", seriesId, "episodes", episodeId, "files"] as const,
  seriesLookup: (query: string, year: number | undefined) =>
    ["series-lookup", query, year ?? ""] as const,
  calendarAll: () => ["calendar"] as const,
  calendarEntries: (range: CalendarRange) => ["calendar", range] as const,
  calendarTokens: () => ["calendar-tokens"] as const,

  artistsAll: () => ["artists"] as const,
  artists: (filters: ArtistListFilters) => ["artists", filters] as const,
  artist: (id: number) => ["artists", id] as const,
  artistLookup: (query: string) => ["artist-lookup", query] as const,
  albumLookup: (query: string) => ["album-lookup", query] as const,

  albumsAll: () => ["albums"] as const,
  albums: (filters: AlbumListFilters) => ["albums", filters] as const,
  /** The latest progress of the search of every missing album. */
  missingSearch: () => ["missing-search"] as const,
  album: (id: number) => ["albums", id] as const,
  albumFiles: (id: number) => ["albums", id, "files"] as const,
  albumAcquisition: (id: number) => ["albums", id, "acquisition"] as const,
  albumManualImport: (id: number) => ["albums", id, "manual-import"] as const,
  albumManualImportFiles: (id: number, grabId: number) =>
    ["albums", id, "manual-import", grabId] as const,
  metadataProfiles: () => ["metadata-profiles"] as const,

  rootFolders: () => ["root-folders"] as const,
  qualityProfiles: () => ["quality-profiles"] as const,
  browse: (path: string) => ["fs-browse", path] as const,

  /** A release picker's search, outside every library's keys. */
  releasePicker: {
    movie: (id: number) => ["release-picker", "movie", id] as const,
    series: (id: number) => ["release-picker", "series", id] as const,
    season: (seriesId: number, seasonNumber: number) =>
      ["release-picker", "season", seriesId, seasonNumber] as const,
    episode: (seriesId: number, episodeId: number) =>
      ["release-picker", "episode", seriesId, episodeId] as const,
    album: (artistId: number, albumId: number) =>
      ["release-picker", "album", artistId, albumId] as const,
    query: ({ text, category, indexers }: ReleaseQuery) =>
      ["release-picker", "query", text, category ?? "", (indexers ?? []).join(",")] as const,
  },

  adminRequests: (status: string | undefined) => ["admin-requests", status ?? ""] as const,
};
