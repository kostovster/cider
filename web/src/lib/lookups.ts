import type { QueryClient } from "@tanstack/react-query";

import type {
  AlbumCandidateView,
  ArtistCandidateView,
  LibraryMediaView,
  MovieCandidateView,
  SeriesCandidateView,
} from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import type { TitleKind } from "@/lib/titlePath";
import { unreachable } from "@/lib/utils";

/** The title a `removed` frame of each library names. */
export const REMOVED_KIND = {
  movies: "movie",
  tv: "series",
  music: "artist",
} as const satisfies Record<LibraryMediaView, TitleKind>;

/**
 * Takes a title that left the library out of the lookups already answered, so every row
 * offers it at once, and reads them anew.
 */
export function forgetInLookups(
  queryClient: QueryClient,
  { kind, id }: { kind: TitleKind; id: number },
): void {
  const patch = <C>(lookup: TitleKind, change: (candidate: C) => C) => {
    const queryKey = queryKeys.lookups(lookup);
    queryClient.setQueriesData<C[]>({ queryKey }, (answer) => answer?.map(change));
    // invalidateQueries never rejects; a failed re-read shows in the lookup's own error state.
    void queryClient.invalidateQueries({ queryKey });
  };
  const without = <C extends { library: { id: number } | null }>(candidate: C): C =>
    candidate.library?.id === id ? { ...candidate, library: null } : candidate;
  switch (kind) {
    case "movie":
      patch<MovieCandidateView>("movie", without);
      return;
    case "series":
      patch<SeriesCandidateView>("series", without);
      return;
    case "artist":
      patch<ArtistCandidateView>("artist", without);
      patch<AlbumCandidateView>("album", (candidate) =>
        candidate.artist_id === id ? { ...candidate, library: null, artist_id: null } : candidate,
      );
      return;
    case "album":
      patch<AlbumCandidateView>("album", without);
      return;
    default:
      unreachable(kind, `Unknown title kind: ${String(kind)}`);
  }
}
