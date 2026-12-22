import { byMatch, nameQuery, type SearchedName } from "@/lib/names";
import { titlePath } from "@/lib/titlePath";
import type { AlbumCandidateView } from "@/lib/api";
import type { AddPick } from "@/store/add-title";

/** What a looked-up title is. */
export type PickKind = "movie" | "series" | "artist" | "album";

/** The album a pick names, or `null` when it is no album. */
export function albumOf(pick: AddPick): AlbumCandidateView | null {
  return pick.kind === "artist" && "release_type" in pick.candidate ? pick.candidate : null;
}

export function pickKind(pick: AddPick): PickKind {
  return albumOf(pick) === null ? pick.kind : "album";
}

/** Names a pick apart from every other one: "movie:62". */
export function pickKey({ kind, candidate }: AddPick): string {
  if (kind === "artist") {
    return "release_type" in candidate ? `album:${candidate.mb_id}` : `artist:${candidate.mb_id}`;
  }
  return `${kind}:${candidate.tmdb_id ?? candidate.title}`;
}

/** The page of the library's own title a pick stands for, or `null` when cider lacks it. */
export function libraryPath(pick: AddPick): string | null {
  const { library } = pick.candidate;
  return library === null ? null : titlePath(pickKind(pick), library.id);
}

function searchedName({ kind, candidate }: AddPick): SearchedName {
  switch (kind) {
    case "movie":
      return { title: candidate.title };
    case "series":
      return { title: candidate.title, also: candidate.original_title };
    case "artist":
      return "release_type" in candidate
        ? { title: candidate.title, credit: candidate.artist_name ?? "" }
        : { title: candidate.name };
  }
}

/** A provider's answer with what is named as typed first, else in the order it came. */
export function bestNamedFirst(typed: string, picks: readonly AddPick[]): AddPick[] {
  return byMatch(picks, nameQuery(typed), searchedName);
}

/** MusicBrainz's answer of one kind, best named first, and how many of it show unasked. */
export interface MusicGroup {
  readonly kind: "artist" | "album";
  readonly picks: readonly AddPick[];
  readonly shown: number;
}

const SHOWN_UNASKED = { artist: 3, album: 5 } as const;

/** Its artists and its albums, the group whose first title is named better leading. */
export function musicGroups(
  typed: string,
  { artists, albums }: { artists: readonly AddPick[]; albums: readonly AddPick[] },
): readonly MusicGroup[] {
  const group = (kind: MusicGroup["kind"], picks: readonly AddPick[]): MusicGroup => ({
    kind,
    picks: bestNamedFirst(typed, picks),
    shown: SHOWN_UNASKED[kind],
  });
  const groups = [group("artist", artists), group("album", albums)];
  const [best] = bestNamedFirst(
    typed,
    groups.flatMap(({ picks }) => picks.slice(0, 1)),
  );
  return best !== undefined && albumOf(best) !== null ? groups.reverse() : groups;
}
