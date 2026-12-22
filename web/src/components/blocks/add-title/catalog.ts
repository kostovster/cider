import { useQuery } from "@tanstack/react-query";

import { queries } from "@/lib/queries";
import type { AddPick, AddTitleKind } from "@/store/add-title";

interface CatalogSearch {
  picks: AddPick[];
  loading: boolean;
  error: Error | null;
  partialError: string | null;
  retry: () => void;
}

export function useCatalogSearch(
  kind: AddTitleKind,
  query: string,
  searching: boolean,
): CatalogSearch {
  const asked = (wanted: AddTitleKind) => searching && kind === wanted && query.length > 0;
  const movieLookup = useQuery({ ...queries.movieLookup(query), enabled: asked("movie") });
  const seriesLookup = useQuery({ ...queries.seriesLookup(query), enabled: asked("series") });
  const music = useMusicCatalogSearch(query, asked("artist"));
  if (kind === "artist") {
    return music;
  }
  const lookup = kind === "movie" ? movieLookup : seriesLookup;
  const picks: AddPick[] =
    kind === "movie"
      ? (movieLookup.data ?? []).map((candidate) => ({ kind, candidate }))
      : (seriesLookup.data ?? []).map((candidate) => ({ kind, candidate }));
  return {
    picks,
    loading: lookup.isLoading,
    error: lookup.error,
    partialError: null,
    retry: () => {
      // refetch never rejects; a failure renders the lookup error again.
      void lookup.refetch();
    },
  };
}

// The music search is blended: artist candidates and album (release-group)
// candidates run as two queries and render as one labelled list, so an album or
// VA-compilation title surfaces even though the library is artist-centric.
function useMusicCatalogSearch(query: string, enabled: boolean): CatalogSearch {
  const artistLookup = useQuery({ ...queries.artistLookup(query), enabled });
  const albumLookup = useQuery({ ...queries.albumLookup(query), enabled });
  const candidates = [...(artistLookup.data ?? []), ...(albumLookup.data ?? [])];
  // A failed leg is never silent: with results from the other leg it degrades to
  // a partial list plus a visible notice; with nothing to show it surfaces as the
  // full retryable error state.
  const error = artistLookup.error ?? albumLookup.error;
  return {
    picks: candidates.map((candidate) => ({ kind: "artist", candidate })),
    loading: artistLookup.isLoading || albumLookup.isLoading,
    error: candidates.length === 0 ? error : null,
    partialError:
      error && candidates.length > 0
        ? `${artistLookup.error ? "Artist" : "Album"} search failed, so the results are partial.`
        : null,
    retry: () => {
      // refetch never rejects; a failure renders the lookup error again.
      void artistLookup.refetch();
      void albumLookup.refetch();
    },
  };
}
