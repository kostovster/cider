import type { EpisodeView, MovieView, SeriesView } from "@/lib/api";
import { episodeCode } from "@/lib/seriesMeta";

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
