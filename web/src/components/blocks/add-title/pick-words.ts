import { albumOf, pickKind, type PickKind } from "@/lib/addTitle";
import type { ArtistCandidateView } from "@/lib/api";
import { releaseTypeSingularLabel } from "@/lib/musicMeta";
import type { Thumb } from "@/components/primitives/artwork";
import { kindThumb } from "@/components/primitives/kind-thumb";
import type { AddPick, AddTitleKind } from "@/store/add-title";

interface KindCopy {
  readonly title: string;
  readonly placeholder: string;
  /** Its titles, in a sentence about their folder or profile. */
  readonly noun: string;
}

/** The Add dialog's words for each kind it searches for. */
export const KIND_COPY: Readonly<Record<AddTitleKind, KindCopy>> = {
  movie: { title: "Add movie", placeholder: "Search TMDB for a movie", noun: "movies" },
  series: { title: "Add series", placeholder: "Search TMDB for a series", noun: "series" },
  artist: {
    title: "Add artist or album",
    placeholder: "Search MusicBrainz for an artist or album",
    noun: "music",
  },
};

/** The Add button's words for each kind of pick. */
export const ADD_LABEL: Readonly<Record<PickKind, string>> = {
  movie: "Add movie",
  series: "Add series",
  artist: "Add artist",
  album: "Add album",
};

function said(parts: readonly (string | number | null | undefined)[]): string {
  return parts.filter((part) => part !== null && part !== undefined && part !== "").join(" · ");
}

function artistLine({ country, disambiguation }: ArtistCandidateView): string {
  return said([country, disambiguation]);
}

/** The muted lines under a pick's name in the results; empty when nothing is known. */
export function resultLine(pick: AddPick): string {
  if (pick.kind !== "artist") {
    return pick.candidate.overview ?? "";
  }
  const { candidate } = pick;
  return "release_type" in candidate
    ? said([
        candidate.artist_name ?? "Unknown artist",
        releaseTypeSingularLabel(candidate.release_type),
      ])
    : artistLine(candidate);
}

/** The year beside a pick's name. */
export function pickYear({ candidate }: AddPick): number | null {
  return "year" in candidate ? (candidate.year ?? null) : null;
}

/** The line under a pick's name in the Add dialog: "Movie · 2024 · TMDB". */
export function pickMeta(pick: AddPick): string {
  if (pick.kind !== "artist") {
    return said([pick.kind === "series" ? "Series" : "Movie", pick.candidate.year, "TMDB"]);
  }
  const { candidate } = pick;
  return "release_type" in candidate
    ? said(["Album", candidate.artist_name, candidate.year, "MusicBrainz"])
    : said(["Artist", artistLine(candidate), "MusicBrainz"]);
}

export function pickThumb(pick: AddPick): Thumb {
  const image =
    pick.kind === "artist"
      ? (albumOf(pick)?.cover_art_url ?? null)
      : (pick.candidate.poster_url ?? null);
  return kindThumb(pickKind(pick), image);
}
