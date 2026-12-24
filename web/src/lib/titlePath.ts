import { ADMIN_HOME, PORTAL_HOME } from "@/lib/pages";
import type { PortalKind } from "@/lib/portalKind";

/** What a title of the library is. */
export type TitleKind = "movie" | "series" | "artist" | "album";

const TITLE_SEGMENTS = {
  movie: "movies",
  series: "series",
  artist: "artists",
  album: "albums",
} as const satisfies Record<TitleKind, string>;

/** The path every admin page of a kind lies at or below: `/admin/albums`. */
export function titlesRoot(kind: TitleKind): string {
  return `${ADMIN_HOME}/${TITLE_SEGMENTS[kind]}`;
}

export type MovieLens = "all" | "missing" | "downloading" | "monitored" | "unmonitored";
export type SeriesLens =
  "all" | "on-disk" | "missing" | "downloading" | "monitored" | "unmonitored";
export type MusicLens = "all" | "missing" | "monitored" | "unmonitored";

interface ListLens {
  readonly movie: MovieLens;
  readonly series: SeriesLens;
  readonly artist: MusicLens;
}

/** The search parameter naming the lens a list opens on. */
export const LENS_PARAM = "lens";

/** A library's list, opened on a lens when one is given: `/admin/movies?lens=missing`. */
export function listPath<K extends keyof ListLens>(kind: K, lens?: ListLens[K]): string {
  const path = titlesRoot(kind);
  return lens === undefined ? path : `${path}?${LENS_PARAM}=${lens}`;
}

type PathOptions<K extends TitleKind> = K extends "series"
  ? [opts?: { readonly episode?: number }]
  : [];

/** A title's page on the request portal, by a movie's TMDB id or a series' TVDB id. */
export function portalTitlePath(kind: PortalKind, id: number): string {
  return `${PORTAL_HOME}/${TITLE_SEGMENTS[kind]}/${id}`;
}

/** The search parameter naming the episode a series page opens on. */
export const EPISODE_PARAM = "episode";

/** A title's detail page: `/admin/movies/12`; a series' with `episode` opens on that episode. */
export function titlePath<K extends TitleKind>(
  kind: K,
  id: number,
  ...[opts]: PathOptions<K>
): string {
  const path = `${titlesRoot(kind)}/${id}`;
  return opts?.episode === undefined ? path : `${path}?${EPISODE_PARAM}=${opts.episode}`;
}
