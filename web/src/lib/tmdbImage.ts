/**
 * All artwork is served through the backend cache proxy at `GET /api/artwork`
 * (authenticated by the ambient session cookie the `<img>` sends
 * automatically), rather than hotlinked from TMDB / Cover Art Archive /
 * Wikimedia. `tmdbImage` wraps an origin artwork URL as
 * `/api/artwork?url=<encoded>`.
 *
 * The size hint is preserved by rewriting the size segment of a TMDB image URL
 * to the requested rendition BEFORE wrapping (a ~180px thumbnail costs far less
 * than the full-res `original`, up to 2000x3000). The rewrite is anchored to the
 * `image.tmdb.org` host, so any other URL — even one that happens to contain a
 * `/t/p/<seg>/` path — is wrapped as-is. An empty URL is passed through
 * unchanged.
 */
export type TmdbImageSize =
  "w92" | "w154" | "w185" | "w342" | "w500" | "w780" | "w1280" | "original";

const TMDB_SIZE_SEGMENT = /(https:\/\/image\.tmdb\.org\/t\/p\/)[^/]+(\/)/;

export function tmdbImage(url: string, size: TmdbImageSize): string {
  if (!url) {
    return url;
  }
  const sized = url.replace(TMDB_SIZE_SEGMENT, `$1${size}$2`);
  return `/api/artwork?url=${encodeURIComponent(sized)}`;
}
