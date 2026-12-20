import { Disc3, Film, Tv, type LucideIcon } from "lucide-react";

import type { LibraryMediaView } from "@/lib/api";

/** Every library, in the order the UI lists them. */
export const LIBRARY_MEDIA = [
  "movies",
  "tv",
  "music",
] as const satisfies readonly LibraryMediaView[];

interface LibraryMedia {
  label: string;
  one: string;
  many: string;
  word: string;
  icon: LucideIcon;
}

/**
 * How the UI names each library: its `label`, the nouns for `one` and `many`
 * of its titles, its `word` inside a sentence, and its tile `icon`.
 */
export const MEDIA: Readonly<Record<LibraryMediaView, LibraryMedia>> = {
  movies: { label: "Movies", one: "movie", many: "movies", word: "movies", icon: Film },
  tv: { label: "Series", one: "series", many: "series", word: "series", icon: Tv },
  music: { label: "Music", one: "artist", many: "artists", word: "music", icon: Disc3 },
};

/** The library a title of each kind belongs to. */
export const TITLE_LIBRARY = {
  movie: "movies",
  series: "tv",
  season: "tv",
  episode: "tv",
  artist: "music",
  album: "music",
  music: "music",
} as const satisfies Record<string, LibraryMediaView>;

/** The library `value` names, or `null` when it names none. */
export function libraryMediaOf(value: string): LibraryMediaView | null {
  return LIBRARY_MEDIA.find((media) => media === value) ?? null;
}
