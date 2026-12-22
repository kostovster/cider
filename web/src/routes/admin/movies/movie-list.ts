import type { MovieView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import type { Lens } from "@/hooks/useLibraryList";
import type { SortOption } from "@/components/blocks/library-list";

type MovieLens = "all" | "missing" | "downloading" | "monitored" | "unmonitored";

/** A monitored movie with no file and none on the way: searched for, or not out yet. */
export function isMissing(movie: Pick<MovieView, "monitored" | "state">): boolean {
  return movie.monitored && (movie.state === "missing" || movie.state === "upcoming");
}

export const MOVIE_LENSES: readonly [Lens<MovieView, MovieLens>, ...Lens<MovieView, MovieLens>[]] =
  [
    { value: "all", label: "All", keeps: () => true },
    { value: "missing", label: "Missing", keeps: isMissing },
    { value: "downloading", label: "Downloading", keeps: (movie) => movie.state === "downloading" },
    { value: "monitored", label: "Monitored", keeps: (movie) => movie.monitored },
    { value: "unmonitored", label: "Not monitored", keeps: (movie) => !movie.monitored },
  ];

export function movieMatches(movie: MovieView, needle: string): boolean {
  return (
    movie.title.toLocaleLowerCase().includes(needle) ||
    (movie.original_title?.toLocaleLowerCase().includes(needle) ?? false)
  );
}

export const MOVIE_SORTS = [
  { value: "added", label: "Added" },
  { value: "title", label: "Title" },
  { value: "year", label: "Year" },
  { value: "size", label: "Size" },
  { value: "imported", label: "Last imported" },
] as const satisfies readonly SortOption<string>[];
export type MovieSort = (typeof MOVIE_SORTS)[number]["value"];

type Order = (a: MovieView, b: MovieView) => number;

function newestFirst(a: string | null | undefined, b: string | null | undefined): number {
  if (!a || !b) {
    return !a && !b ? 0 : a ? -1 : 1;
  }
  return Date.parse(b) - Date.parse(a);
}

const ORDER: Readonly<Record<MovieSort, Order>> = {
  added: (a, b) => newestFirst(a.added_at, b.added_at),
  title: (a, b) => a.title.localeCompare(b.title),
  year: (a, b) => (b.year ?? 0) - (a.year ?? 0),
  size: (a, b) => (b.size_bytes ?? 0) - (a.size_bytes ?? 0),
  imported: (a, b) => newestFirst(a.last_imported_at, b.last_imported_at),
};

export function sortMovies(movies: readonly MovieView[], sort: MovieSort): MovieView[] {
  return [...movies].sort(ORDER[sort]);
}

interface MissingGroups {
  readonly searched: readonly MovieView[];
  readonly notOut: readonly MovieView[];
}

/** The Missing lens's two groups, each in the list's order: missing movies the search looks for, and movies held until their release. */
export function groupMissing(movies: readonly MovieView[]): MissingGroups {
  return {
    searched: movies.filter((movie) => movie.state === "missing"),
    notOut: movies.filter((movie) => movie.state === "upcoming"),
  };
}

/** The desktop subtitle: "12 monitored movies have no file · 8 of them are not out yet". */
export function moviesSubtitle(movies: readonly MovieView[]): string {
  const missing = movies.filter(isMissing);
  if (missing.length === 0) {
    return "Every monitored movie has a file";
  }
  const lead = `${formatCountOf(missing.length, {
    one: "monitored movie has",
    many: "monitored movies have",
  })} no file`;
  const notOut = missing.filter((movie) => movie.state === "upcoming").length;
  if (notOut === 0) {
    return lead;
  }
  const tail = missing.length === 1 ? "it is not out yet" : `${notOut} of them are not out yet`;
  return `${lead} · ${tail}`;
}
