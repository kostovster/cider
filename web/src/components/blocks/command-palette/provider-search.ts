import { useQuery } from "@tanstack/react-query";

import { bestNamedFirst } from "@/lib/addTitle";
import { inTurn } from "@/lib/names";
import { queries } from "@/lib/queries";
import type { AddPick } from "@/store/add-title";

/** What a provider answered. */
export interface ProviderAnswer {
  readonly picks: readonly AddPick[];
  readonly loading: boolean;
  readonly error: Error | null;
  readonly retry: () => void;
}

interface Lookup {
  readonly isLoading: boolean;
  readonly error: Error | null;
  readonly refetch: () => Promise<unknown>;
}

function answer(lookups: readonly Lookup[], picks: readonly AddPick[]): ProviderAnswer {
  return {
    picks,
    loading: lookups.some((lookup) => lookup.isLoading),
    error: lookups.find((lookup) => lookup.error !== null)?.error ?? null,
    retry: () => {
      // refetch never rejects; a failure renders the group's error state again.
      for (const lookup of lookups) {
        void lookup.refetch();
      }
    },
  };
}

/** TMDB's movies and series for `words`, in turn, what is named so first. */
export function useTmdbSearch(words: string, asked: boolean): ProviderAnswer {
  const movies = useQuery({ ...queries.movieLookup(words), enabled: asked });
  const series = useQuery({ ...queries.seriesLookup(words), enabled: asked });
  const moviePicks = (movies.data ?? []).map((candidate): AddPick => ({
    kind: "movie",
    candidate,
  }));
  const seriesPicks = (series.data ?? []).map((candidate): AddPick => ({
    kind: "series",
    candidate,
  }));
  const picks = inTurn(bestNamedFirst(words, moviePicks), bestNamedFirst(words, seriesPicks));
  return answer([movies, series], bestNamedFirst(words, picks));
}

/** MusicBrainz's artists and albums for `words`, each answered on its own. */
export function useMusicbrainzSearch(words: string, asked: boolean) {
  const artists = useQuery({ ...queries.artistLookup(words), enabled: asked });
  const albums = useQuery({ ...queries.albumLookup(words), enabled: asked });
  return {
    artist: answer(
      [artists],
      (artists.data ?? []).map((candidate) => ({ kind: "artist", candidate })),
    ),
    album: answer(
      [albums],
      (albums.data ?? []).map((candidate) => ({ kind: "artist", candidate })),
    ),
  };
}
