import type { MovieCandidateView, MovieView, RootFolderView, SeriesCandidateView } from "@/lib/api";
import { EMPTY_ROOT_FOLDER, makeMovie } from "@/test/fixtures";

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
