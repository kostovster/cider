type TitleKind = "movie" | "series" | "artist" | "album";

const SEGMENTS = {
  movie: "movies",
  series: "series",
  artist: "artists",
  album: "albums",
} as const satisfies Record<TitleKind, string>;

type PathOptions<K extends TitleKind> = K extends "series"
  ? [opts?: { readonly episode?: number }]
  : [];

/** The search parameter naming the episode a series page opens on. */
export const EPISODE_PARAM = "episode";

/** A title's detail page: `/admin/movies/12`; a series' with `episode` opens on that episode. */
export function titlePath<K extends TitleKind>(
  kind: K,
  id: number,
  ...[opts]: PathOptions<K>
): string {
  const path = `/admin/${SEGMENTS[kind]}/${id}`;
  return opts?.episode === undefined ? path : `${path}?${EPISODE_PARAM}=${opts.episode}`;
}
