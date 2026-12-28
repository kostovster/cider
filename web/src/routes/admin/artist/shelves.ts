import type { AlbumView } from "@/lib/api";
import { RELEASE_TYPES } from "@/lib/musicMeta";

/** The releases of one type. */
export interface ReleaseGroup {
  readonly type: string;
  readonly albums: readonly AlbumView[];
}

/**
 * An artist's albums, each on one shelf, newest first and undated last: `library` holds
 * something on disk, `wanted` is monitored or downloading with nothing on disk yet, and
 * `rest` is every other one by release type.
 */
export interface Shelves {
  readonly library: readonly AlbumView[];
  readonly wanted: readonly AlbumView[];
  readonly rest: readonly ReleaseGroup[];
}

function releasedMs({ released_at }: AlbumView): number {
  return released_at ? Date.parse(released_at) : Number.NEGATIVE_INFINITY;
}

function newestFirst(a: AlbumView, b: AlbumView): number {
  const [releasedA, releasedB] = [releasedMs(a), releasedMs(b)];
  return releasedA === releasedB ? a.title.localeCompare(b.title) : releasedB - releasedA;
}

function shelfOf(album: AlbumView): keyof Shelves {
  if (album.have_track_count > 0) {
    return "library";
  }
  return album.monitored || album.state === "downloading" ? "wanted" : "rest";
}

function byReleaseType(albums: readonly AlbumView[]): ReleaseGroup[] {
  const types = new Set<string>([
    ...RELEASE_TYPES,
    ...albums.map(({ release_type }) => release_type),
  ]);
  return [...types]
    .map((type) => ({ type, albums: albums.filter((album) => album.release_type === type) }))
    .filter((group) => group.albums.length > 0);
}

export function shelvesOf(albums: readonly AlbumView[]): Shelves {
  const ordered = [...albums].sort(newestFirst);
  const on = (shelf: keyof Shelves) => ordered.filter((album) => shelfOf(album) === shelf);
  return { library: on("library"), wanted: on("wanted"), rest: byReleaseType(on("rest")) };
}
