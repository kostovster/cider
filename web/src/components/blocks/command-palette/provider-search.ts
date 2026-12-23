import { useQuery, type UseQueryResult } from "@tanstack/react-query";

import { bestNamedFirst } from "@/lib/addTitle";
import { inTurn } from "@/lib/names";
import { queries } from "@/lib/queries";
import {
  lookupFailure,
  type LookupFailure,
  type NamedLookup,
} from "@/components/blocks/add-title/lookup-failure";
import type { AddPick } from "@/store/add-title";

/** What a provider answered: `picks` are empty while it loads and when `error` stands. */
export interface ProviderAnswer extends LookupFailure {
  readonly picks: readonly AddPick[];
  readonly loading: boolean;
  readonly retry: () => void;
}

type Lookup = readonly [NamedLookup["name"], UseQueryResult<readonly unknown[]>];

function answer(lookups: readonly Lookup[], picks: readonly AddPick[]): ProviderAnswer {
  const retry = () => {
    // refetch never rejects; a failure renders the group's error state again.
    for (const [, lookup] of lookups) {
      void lookup.refetch();
    }
  };
  if (lookups.some(([, lookup]) => lookup.isLoading)) {
    return { picks: [], loading: true, error: null, partialError: null, retry };
  }
  const read = lookups.map(([name, { error, data }]) => ({ name, error, data }));
  return { picks, loading: false, ...lookupFailure(read, picks.length > 0), retry };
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
  return answer(
    [
      ["Movie", movies],
      ["Series", series],
    ],
    bestNamedFirst(words, picks),
  );
}

/** MusicBrainz's artists and albums for `words`, each answered on its own. */
export function useMusicbrainzSearch(words: string, asked: boolean) {
  const artists = useQuery({ ...queries.artistLookup(words), enabled: asked });
  const albums = useQuery({ ...queries.albumLookup(words), enabled: asked });
  return {
    artist: answer(
      [["Artist", artists]],
      (artists.data ?? []).map((candidate) => ({ kind: "artist", candidate })),
    ),
    album: answer(
      [["Album", albums]],
      (albums.data ?? []).map((candidate) => ({ kind: "artist", candidate })),
    ),
  };
}
