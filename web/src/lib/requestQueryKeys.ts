export const requestKeys = {
  all: () => ["request"] as const,
  me: () => ["request", "me"] as const,
  /** Every browse list and title page. */
  browse: () => ["request", "browse"] as const,
  browseMovies: (q: string) => ["request", "browse", "movies", q] as const,
  browseSeries: (q: string) => ["request", "browse", "series", q] as const,
  movieDetail: (tmdbId: number) => ["request", "browse", "movie", tmdbId] as const,
  seriesDetail: (tvdbId: number) => ["request", "browse", "series-detail", tvdbId] as const,
  myRequests: () => ["request", "me", "requests"] as const,
} as const;
