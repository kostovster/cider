import { keepPreviousData, useQuery, type UseQueryResult } from "@tanstack/react-query";

import { bestNamedFirst, musicGroups } from "@/lib/addTitle";
import { queries } from "@/lib/queries";
import type { AddPick, AddTitleKind } from "@/store/add-title";

/** Titles under one heading, `shown` of them until all are asked for. */
export interface CatalogGroup {
  readonly noun: "artists" | "albums" | null;
  readonly picks: readonly AddPick[];
  readonly shown: number;
}

/** One search of a provider, as the dialog shows it. */
export interface CatalogSearch {
  readonly groups: readonly CatalogGroup[];
  readonly loading: boolean;
  readonly error: Error | null;
  readonly partialError: string | null;
  readonly retry: () => void;
}

// The last answer stays while the next one loads, but an empty one says nothing of new words.
function isFirstLoad({ isLoading, isPlaceholderData, data }: UseQueryResult<unknown[]>): boolean {
  return isLoading || (isPlaceholderData && data?.length === 0);
}

/** What the kind's provider has under `words`, best named first; nothing is asked for no words. */
export function useCatalogSearch(kind: AddTitleKind, words: string): CatalogSearch {
  const asked = (wanted: AddTitleKind) => ({
    enabled: kind === wanted && words !== "",
    placeholderData: keepPreviousData,
  });
  const movies = useQuery({ ...queries.movieLookup(words), ...asked("movie") });
  const series = useQuery({ ...queries.seriesLookup(words), ...asked("series") });
  const music = useMusicCatalog(words, asked("artist"));
  if (kind === "artist") {
    return music;
  }
  const lookup = kind === "movie" ? movies : series;
  const picks: AddPick[] =
    kind === "movie"
      ? (movies.data ?? []).map((candidate) => ({ kind, candidate }))
      : (series.data ?? []).map((candidate) => ({ kind, candidate }));
  return {
    groups: [{ noun: null, picks: bestNamedFirst(words, picks), shown: picks.length }],
    loading: isFirstLoad(lookup),
    error: lookup.error,
    partialError: null,
    // refetch never rejects; a failure renders the lookup error again.
    retry: () => void lookup.refetch(),
  };
}

function useMusicCatalog(
  words: string,
  asked: { enabled: boolean; placeholderData: typeof keepPreviousData },
): CatalogSearch {
  const artists = useQuery({ ...queries.artistLookup(words), ...asked });
  const albums = useQuery({ ...queries.albumLookup(words), ...asked });
  const groups = musicGroups(words, {
    artists: (artists.data ?? []).map((candidate) => ({ kind: "artist", candidate })),
    albums: (albums.data ?? []).map((candidate) => ({ kind: "artist", candidate })),
  }).map(({ kind, picks, shown }) => ({ noun: `${kind}s` as const, picks, shown }));
  // One failed read leaves the other's titles under a notice; with none it is the error.
  const error = artists.error ?? albums.error;
  const found = groups.some(({ picks }) => picks.length > 0);
  return {
    groups,
    loading: isFirstLoad(artists) || isFirstLoad(albums),
    error: found ? null : error,
    partialError:
      error && found
        ? `${artists.error ? "Artist" : "Album"} search failed, so the results are partial.`
        : null,
    retry: () => {
      // refetch never rejects; a failure renders the lookup error again.
      void artists.refetch();
      void albums.refetch();
    },
  };
}
