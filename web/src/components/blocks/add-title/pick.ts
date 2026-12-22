import type { AlbumCandidateView, ArtistCandidateView, ArtistView } from "@/lib/api";
import { releaseTypeSingularLabel } from "@/lib/musicMeta";
import { kindThumb } from "@/components/primitives/kind-thumb";
import type { Thumb } from "@/components/primitives/artwork";
import type { AddPick, AddTitleKind } from "@/store/add-title";

export interface KindCopy {
  title: string;
  searchLabel: string;
  searchPlaceholder: string;
  promptTitle: string;
  promptDescription: string;
  monitorLabel: string;
  rootFolderNoun: string;
}

export const KIND_COPY: Record<AddTitleKind, KindCopy> = {
  movie: {
    title: "Add movie",
    searchLabel: "TMDB search",
    searchPlaceholder: "Search by title…",
    promptTitle: "Search TMDB to add a movie",
    promptDescription: "Find a film by title and configure how cider tracks it.",
    monitorLabel: "Monitor movie",
    rootFolderNoun: "movies",
  },
  series: {
    title: "Add series",
    searchLabel: "TMDB search",
    searchPlaceholder: "Search by title…",
    promptTitle: "Search TMDB to add a series",
    promptDescription: "Find a show by title and configure how cider tracks it.",
    monitorLabel: "Monitor all episodes",
    rootFolderNoun: "series",
  },
  artist: {
    title: "Add artist",
    searchLabel: "MusicBrainz search",
    searchPlaceholder: "Search for an artist…",
    promptTitle: "Search MusicBrainz to add an artist",
    promptDescription: "Find an artist by name and configure how cider tracks them.",
    monitorLabel: "Monitor all albums",
    rootFolderNoun: "music",
  },
};

export type Candidate = AddPick["candidate"];

// Of the candidates, only an album declares `release_type` and only the two music ones `mb_id`.
export function isAlbumCandidate(candidate: Candidate): candidate is AlbumCandidateView {
  return "release_type" in candidate;
}

export function isArtistCandidate(candidate: Candidate): candidate is ArtistCandidateView {
  return "mb_id" in candidate && !("release_type" in candidate);
}

// The library's artist an album pick credits, matched by MusicBrainz id as the ⌘K palette matches one.
export function heldArtistOf(
  album: AlbumCandidateView | null,
  artists: readonly ArtistView[] | undefined,
): ArtistView | null {
  const credited = album?.artist_mb_id;
  if (!credited) {
    return null;
  }
  return (artists ?? []).find((artist) => artist.mb_id === credited) ?? null;
}

export function candidateTitle(candidate: Candidate): string {
  return isArtistCandidate(candidate) ? candidate.name : candidate.title;
}

export function albumSecondary(candidate: AlbumCandidateView): string {
  const artist = candidate.artist_name ?? "Unknown artist";
  return `${artist} · ${releaseTypeSingularLabel(candidate.release_type)}`;
}

export function artistSecondary(candidate: ArtistCandidateView): string | null {
  const parts = [candidate.country, candidate.disambiguation].filter((part): part is string =>
    Boolean(part),
  );
  return parts.length > 0 ? parts.join(" · ") : null;
}

export function candidateKey(candidate: Candidate): string {
  if (isAlbumCandidate(candidate)) {
    return `rg-${candidate.mb_id}`;
  }
  if (isArtistCandidate(candidate)) {
    return `mb-${candidate.mb_id}`;
  }
  if ("tmdb_id" in candidate && typeof candidate.tmdb_id === "number") {
    return `tmdb-${candidate.tmdb_id}`;
  }
  return candidateTitle(candidate);
}

export function candidateMeta({ kind, candidate }: AddPick): string {
  const parts: (string | null | undefined)[] = isAlbumCandidate(candidate)
    ? [
        "Album",
        candidate.artist_name,
        candidate.year ? String(candidate.year) : null,
        "MusicBrainz",
      ]
    : isArtistCandidate(candidate)
      ? ["Artist", artistSecondary(candidate), "MusicBrainz"]
      : [
          kind === "series" ? "Series" : "Movie",
          candidate.year ? String(candidate.year) : null,
          "TMDB",
        ];
  return parts.filter((part): part is string => Boolean(part)).join(" · ");
}

export function candidateThumb(pick: AddPick): Thumb {
  if (pick.kind !== "artist") {
    return kindThumb(pick.kind, pick.candidate.poster_url ?? null);
  }
  return isAlbumCandidate(pick.candidate)
    ? kindThumb("album", pick.candidate.cover_art_url)
    : kindThumb("artist", null);
}

export function albumOf(pick: AddPick): AlbumCandidateView | null {
  return isAlbumCandidate(pick.candidate) ? pick.candidate : null;
}

export function addIds(pick: AddPick) {
  const album = albumOf(pick);
  return {
    seriesTmdbId: pick.kind === "series" ? (pick.candidate.tmdb_id ?? null) : null,
    // An album candidate adds its credited artist; a creditless album cannot be added.
    artistMbId:
      pick.kind !== "artist" ? null : album ? (album.artist_mb_id ?? null) : pick.candidate.mb_id,
    releaseGroupMbId: album ? album.mb_id : null,
  };
}
