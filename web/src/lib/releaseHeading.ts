import type { EpisodeView, MovieView, SeriesView } from "@/lib/api";
import { qualityTierLabel } from "@/lib/movieMeta";
import { episodeCode } from "@/lib/seriesMeta";

/** What a pick for a movie or an episode does to the file of `quality` it holds. */
export function pickReplaces(quality: string | null | undefined): string {
  const file = quality && quality !== "Unknown" ? qualityTierLabel(quality) : "file";
  return `A copy you pick replaces your ${file}.`;
}

/** What a pick among a season's packs does to the files the season holds. */
export const PACK_REPLACES =
  "A pack you pick fills what is missing and replaces your files that are no better.";

/** What a pick for a whole series may do to its files: one naming no season replaces none. */
export const SERIES_PICK_REPLACES =
  "A season or episode you pick can replace the files you have of it.";

/** The line under a movie's "Releases" dialog: its title and year. */
export function movieReleasesSubject(movie: Pick<MovieView, "title" | "year">): string {
  return movie.year ? `${movie.title} · ${movie.year}` : movie.title;
}

/** The line under an episode's "Releases" dialog: its series, its code and its title if it has one. */
export function episodeReleasesSubject({
  series,
  seasonNumber,
  episode,
}: {
  series: Pick<SeriesView, "title">;
  seasonNumber: number;
  episode: Pick<EpisodeView, "number" | "title">;
}): string {
  const code = `${series.title} · ${episodeCode(seasonNumber, episode.number)}`;
  return episode.title ? `${code} · ${episode.title}` : code;
}
