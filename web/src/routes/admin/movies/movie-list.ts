import type { MovieView } from "@/lib/api";
import { dotJoin, formatCount, formatCountOf } from "@/lib/format";
import type { Lens } from "@/hooks/useLibraryList";
import type { SortOption } from "@/components/blocks/library-list";

type MovieLens = "all" | "missing" | "downloading" | "monitored" | "unmonitored";

/** A monitored movie with no file and none on the way: searched for, or not out yet. */
export function isWanted(movie: Pick<MovieView, "monitored" | "state">): boolean {
  return movie.monitored && (movie.state === "missing" || movie.state === "upcoming");
}

export const MOVIE_LENSES: readonly [Lens<MovieView, MovieLens>, ...Lens<MovieView, MovieLens>[]] =
  [
    { value: "all", label: "All", keeps: () => true },
    { value: "missing", label: "Missing", keeps: isWanted },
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

interface MissingGroup {
  readonly title: "Nothing found" | "Waiting for a home release" | "Not out yet";
  readonly movies: readonly MovieView[];
}

/** The Missing lens's groups, what the search can still find first; each in the list's order. */
export function groupMissing(movies: readonly MovieView[]): readonly MissingGroup[] {
  const missing = movies.filter((movie) => movie.state === "missing");
  return [
    {
      title: "Nothing found",
      movies: missing.filter((movie) => movie.only_in_cinemas_since === null),
    },
    {
      title: "Waiting for a home release",
      movies: missing.filter((movie) => movie.only_in_cinemas_since !== null),
    },
    { title: "Not out yet", movies: movies.filter((movie) => movie.state === "upcoming") },
  ];
}

/** The desktop subtitle: "8 monitored movies have no file · 5 in cinemas · 3 not out yet". */
export function moviesSubtitle(movies: readonly MovieView[]): string {
  const wanted = movies.filter(isWanted);
  if (wanted.length === 0) {
    return "Every monitored movie has a file";
  }
  const inCinemas = wanted.filter((movie) => movie.only_in_cinemas_since !== null).length;
  const notOut = wanted.filter((movie) => movie.state === "upcoming").length;
  return dotJoin([
    `${formatCountOf(wanted.length, {
      one: "monitored movie has",
      many: "monitored movies have",
    })} no file`,
    inCinemas > 0 ? `${formatCount(inCinemas)} in cinemas` : null,
    notOut > 0 ? `${formatCount(notOut)} not out yet` : null,
  ]);
}
