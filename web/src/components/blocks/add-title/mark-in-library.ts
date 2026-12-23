import type { QueryClient } from "@tanstack/react-query";

import { albumOf, type PickKind } from "@/lib/addTitle";
import type {
  AlbumCandidateView,
  ArtistCandidateView,
  MovieCandidateView,
  SeriesCandidateView,
} from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { unreachable } from "@/lib/utils";
import type { AddPick } from "@/store/add-title";

/** Where the library has a title: its kind and id, and its artist's for music just added. */
export interface LibraryPlace {
  readonly kind: PickKind;
  readonly id: number;
  readonly artistId: number | null;
}

/**
 * Writes a title just added into the lookups already answered, so no row offers to add it
 * again before they are read anew, which this starts.
 */
export function markInLibrary(queryClient: QueryClient, pick: AddPick, place: LibraryPlace): void {
  const patch = <C>(kind: PickKind, change: (candidate: C) => C) => {
    const queryKey = queryKeys.lookups(kind);
    queryClient.setQueriesData<C[]>({ queryKey }, (answer) => answer?.map(change));
    // invalidateQueries never rejects; a failed re-read shows in the lookup's own error state.
    void queryClient.invalidateQueries({ queryKey });
  };
  const library = { id: place.id, held: false };
  switch (pick.kind) {
    case "movie":
      patch<MovieCandidateView>("movie", (candidate) =>
        candidate.tmdb_id === pick.candidate.tmdb_id ? { ...candidate, library } : candidate,
      );
      return;
    case "series":
      patch<SeriesCandidateView>("series", (candidate) =>
        candidate.tmdb_id === pick.candidate.tmdb_id ? { ...candidate, library } : candidate,
      );
      return;
    case "artist": {
      const album = albumOf(pick);
      const { artistId } = place;
      const artist = album === null ? pick.candidate.mb_id : album.artist_mb_id;
      patch<ArtistCandidateView>("artist", (candidate) =>
        artistId !== null && candidate.library === null && candidate.mb_id === artist
          ? { ...candidate, library: { id: artistId, held: false } }
          : candidate,
      );
      patch<AlbumCandidateView>("album", (candidate) => ({
        ...candidate,
        library:
          place.kind === "album" && candidate.mb_id === album?.mb_id ? library : candidate.library,
        // Its other albums are added to the artist from now on.
        artist_id: candidate.artist_id ?? (candidate.artist_mb_id === artist ? artistId : null),
      }));
      return;
    }
    default:
      unreachable(pick, `Unknown pick kind: ${JSON.stringify(pick)}`);
  }
}
