import type {
  AlbumCandidateView,
  MetadataProfileView,
  QualityProfileView,
  RootFolderView,
} from "@/lib/api";
import { byMatch, nameQuery, type SearchedName } from "@/lib/names";
import { titlePath } from "@/lib/titlePath";
import { unreachable } from "@/lib/utils";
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

export function pickTitle({ candidate }: AddPick): string {
  return "title" in candidate ? candidate.title : candidate.name;
}

/** What an add chooses from: the folders and profiles of the pick's own library. */
export interface AddLists {
  readonly rootFolders: readonly RootFolderView[];
  readonly profiles: readonly QualityProfileView[];
  readonly metadataProfiles: readonly MetadataProfileView[];
}

export type Question = "rootFolder" | "qualityProfile" | "seasons" | "albumTypes";

/** What stands in the way of adding a pick, whatever is chosen. */
export type Obstacle = "no_tmdb_id" | "no_artist";

/** Why the pick cannot be added at all, or `null`. */
export function obstacleTo(pick: AddPick): Obstacle | null {
  if (pick.kind === "series" && pick.candidate.tmdb_id == null) {
    return "no_tmdb_id";
  }
  const album = albumOf(pick);
  return album !== null && album.artist_id === null && !album.artist_mb_id ? "no_artist" : null;
}

/**
 * What an add has to ask: a folder or a profile unless there is one of it to use, a series'
 * seasons, an artist's album types. An album of an artist the library holds takes the
 * artist's own folder and profile.
 */
export function addQuestions(pick: AddPick, lists: AddLists): readonly Question[] {
  const album = albumOf(pick);
  if (album !== null && album.artist_id !== null) {
    return [];
  }
  const [folder, ...otherFolders] = lists.rootFolders;
  const asks: Readonly<Record<Question, boolean>> = {
    rootFolder: folder?.state !== "ready" || otherFolders.length > 0,
    qualityProfile: lists.profiles.length !== 1,
    seasons: pick.kind === "series",
    albumTypes:
      pick.kind === "artist" &&
      (album === null
        ? lists.metadataProfiles.length !== 1
        : defaultAlbumTypes(lists) === undefined),
  };
  return QUESTIONS.filter((question) => asks[question]);
}

const QUESTIONS = [
  "rootFolder",
  "qualityProfile",
  "seasons",
  "albumTypes",
] as const satisfies readonly Question[];

/** The album types an artist is added with unless another is chosen. */
export function defaultAlbumTypes({
  metadataProfiles,
}: Pick<AddLists, "metadataProfiles">): MetadataProfileView | undefined {
  return (
    metadataProfiles.find((profile) => profile.is_default) ??
    (metadataProfiles.length === 1 ? metadataProfiles[0] : undefined)
  );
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
    default:
      return unreachable(kind, `Unhandled pick kind: ${String(kind)}`);
  }
}

/** A provider's answer with what is named as typed first, else in the order it came. */
export function bestNamedFirst(typed: string, picks: readonly AddPick[]): AddPick[] {
  return byMatch(picks, { query: nameQuery(typed), nameOf: searchedName });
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
