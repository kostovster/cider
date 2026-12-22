import type { PortalKind } from "@/lib/portalKind";

/** What a title of the library is. */
export type TitleKind = "movie" | "series" | "artist" | "album";

/** How a title's kind is written in a path, the app's and the API's alike. */
export const TITLE_SEGMENTS = {
  movie: "movies",
  series: "series",
  artist: "artists",
  album: "albums",
} as const satisfies Record<TitleKind, string>;

type PathOptions<K extends TitleKind> = K extends "series"
  ? [opts?: { readonly episode?: number }]
  : [];

/** A title's page on the request portal, by a movie's TMDB id or a series' TVDB id. */
export function portalTitlePath(kind: PortalKind, id: number): string {
  return `/request/browse/${TITLE_SEGMENTS[kind]}/${id}`;
}

/** The search parameter naming the episode a series page opens on. */
export const EPISODE_PARAM = "episode";

/** A title's detail page: `/admin/movies/12`; a series' with `episode` opens on that episode. */
export function titlePath<K extends TitleKind>(
  kind: K,
  id: number,
  ...[opts]: PathOptions<K>
): string {
  const path = `/admin/${TITLE_SEGMENTS[kind]}/${id}`;
  return opts?.episode === undefined ? path : `${path}?${EPISODE_PARAM}=${opts.episode}`;
}
