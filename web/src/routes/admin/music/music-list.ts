import type { AlbumListItemView, ArtistView, LibraryState } from "@/lib/api";
import { compareForIndex } from "@/lib/letters";
import { artistInitial } from "@/lib/musicMeta";
import type { Lens } from "@/hooks/useLibraryList";
import type { Thumb } from "@/components/primitives/artwork";

export function artistThumb(artist: ArtistView): Thumb {
  return {
    shape: "round",
    src: artist.image_url ?? null,
    alt: "",
    fallback: { initials: artistInitial(artist.name) },
  };
}

export type MusicLens = "all" | "missing" | "monitored" | "unmonitored";

/**
 * Missing: monitored and served `missing`. An album's served state ignores whether it
 * is monitored, so an unmonitored album without files reads `missing` too.
 */
export function isMissing(item: { state: LibraryState; monitored: boolean }): boolean {
  return item.monitored && item.state === "missing";
}

/** The artist lenses; Missing keeps the artists `missing` counts (missing albums by artist id). */
export function artistLenses(
  missing: ReadonlyMap<number, number>,
): readonly [Lens<ArtistView, MusicLens>, ...Lens<ArtistView, MusicLens>[]] {
  return [
    { value: "all", label: "All", keeps: () => true },
    { value: "missing", label: "Missing", keeps: (artist) => missing.has(artist.id) },
    { value: "monitored", label: "Monitored", keeps: (artist) => artist.monitored },
    { value: "unmonitored", label: "Unmonitored", keeps: (artist) => !artist.monitored },
  ];
}

export function artistMatches(artist: ArtistView, needle: string): boolean {
  return artist.name.toLocaleLowerCase().includes(needle);
}

/** The artists by name, in index order. */
export function sortArtists(artists: readonly ArtistView[]): ArtistView[] {
  return [...artists].sort((a, b) => compareForIndex(a.sort_name, b.sort_name));
}

/** The artists with the most missing albums first, then by name. */
export function sortByMissing(
  artists: readonly ArtistView[],
  missing: ReadonlyMap<number, number>,
): ArtistView[] {
  const count = (artist: ArtistView) => missing.get(artist.id) ?? 0;
  return [...artists].sort(
    (a, b) => count(b) - count(a) || compareForIndex(a.sort_name, b.sort_name),
  );
}

/** How many albums each artist has missing, by artist id. */
export function missingByArtist(albums: readonly AlbumListItemView[]): Map<number, number> {
  const counts = new Map<number, number>();
  for (const album of albums) {
    if (isMissing(album)) {
      counts.set(album.artist_id, (counts.get(album.artist_id) ?? 0) + 1);
    }
  }
  return counts;
}
