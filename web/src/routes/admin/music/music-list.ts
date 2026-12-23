import type { ArtistView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { compareForIndex } from "@/lib/letters";
import { artistInitial, trackCountLabel } from "@/lib/musicMeta";
import type { SearchedName } from "@/lib/names";
import type { Lens } from "@/hooks/useLibraryList";
import type { LinePart } from "@/components/blocks/list-row";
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

export const ARTIST_LENSES: readonly [
  Lens<ArtistView, MusicLens>,
  ...Lens<ArtistView, MusicLens>[],
] = [
  { value: "all", label: "All", keeps: () => true },
  { value: "missing", label: "Missing", keeps: (artist) => artist.missing_albums.length > 0 },
  { value: "monitored", label: "Monitored", keeps: (artist) => artist.monitored },
  { value: "unmonitored", label: "Not monitored", keeps: (artist) => !artist.monitored },
];

export function artistNames(artist: ArtistView): SearchedName {
  return { title: artist.name };
}

/** The artists by name, in index order. */
export function sortArtists(artists: readonly ArtistView[]): ArtistView[] {
  return [...artists].sort((a, b) => compareForIndex(a.name, b.name));
}

/** The artists with the most missing albums first, then by name. */
export function sortByMissing(artists: readonly ArtistView[]): ArtistView[] {
  return [...artists].sort(
    (a, b) => b.missing_albums.length - a.missing_albums.length || compareForIndex(a.name, b.name),
  );
}

/**
 * What an artist misses, in the order served: "2 Slow Stories · 2 tracks missing" for one
 * album, else the first two named and the rest counted; empty with nothing missing. Only the
 * album names may be cut.
 */
export function missingLine({ missing_albums: missing }: ArtistView): LinePart[] {
  const [first, second, ...rest] = missing;
  if (first === undefined) {
    return [];
  }
  if (second === undefined) {
    return [{ cut: first.title }, `${trackCountLabel(first.missing_tracks)} missing`];
  }
  const cut = `${first.title}, ${second.title}`;
  return [rest.length === 0 ? { cut } : { cut, end: `and ${formatCount(rest.length)} more` }];
}
