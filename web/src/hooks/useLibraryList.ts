import { useMemo } from "react";
import { useSearchParams } from "react-router";
import { useQuery, type QueryKey, type UseQueryResult } from "@tanstack/react-query";

import { nameQuery, type SearchedName } from "@/lib/names";
import { LENS_PARAM } from "@/lib/titlePath";

/** A list lens: its URL value, its chip label and the items it keeps. */
export interface Lens<T, V extends string> {
  readonly value: V;
  readonly label: string;
  readonly keeps: (item: T) => boolean;
}

export interface LensChip<V extends string> {
  readonly value: V;
  readonly label: string;
  /** `null` while the count is not known (the list has not loaded). */
  readonly count: number | null;
}

export interface SortOption<S extends string> {
  readonly value: S;
  readonly label: string;
}

const SEARCH_PARAM = "q";
const SORT_PARAM = "sort";
const SHOWN_PARAM = "shown";

export interface LibraryList<T, V extends string> {
  readonly query: UseQueryResult<T[]>;
  readonly lens: V;
  readonly setLens: (lens: V) => void;
  readonly search: string;
  readonly setSearch: (text: string) => void;
  /** Each lens with how many items the search matches under it, `null` until the list loads. */
  readonly chips: readonly LensChip<V>[];
  /** The loaded items the lens keeps and the search matches, in load order. */
  readonly visible: readonly T[];
  /** Drops every URL parameter, the lens, the search and a sort alike, with `replace`. */
  readonly clear: () => void;
}

/**
 * One library list loaded once and narrowed on the client: the lens (`?lens=`, the
 * first lens when absent or unknown) and the search text (`?q=`) live in the URL,
 * written with `replace` so neither adds a history entry; a new one of either starts the
 * list again at its first rows. The search is over the names `nameOf` gives; a list
 * without it has no search, and `?q=` narrows nothing.
 */
export function useLibraryList<T, V extends string>({
  queryKey,
  queryFn,
  lenses,
  nameOf,
}: {
  queryKey: QueryKey;
  queryFn: (signal: AbortSignal) => Promise<T[]>;
  lenses: readonly [Lens<T, V>, ...Lens<T, V>[]];
  nameOf?: (item: T) => SearchedName;
}): LibraryList<T, V> {
  const [params, setParams] = useSearchParams();
  const query = useQuery({ queryKey, queryFn: ({ signal }) => queryFn(signal) });

  const first = lenses[0];
  const lens = lenses.find((l) => l.value === params.get(LENS_PARAM)) ?? first;
  const search = params.get(SEARCH_PARAM) ?? "";

  const write = ({ key, value }: { key: string; value: string | null }) =>
    setParams(
      (prev) => withParam(withParam(prev, { key: SHOWN_PARAM, value: null }), { key, value }),
      { replace: true },
    );

  const { data } = query;
  const { chips, visible } = useMemo(
    () => narrow({ items: data, lenses, lens, search, nameOf }),
    [data, search, lenses, lens, nameOf],
  );

  return {
    query,
    lens: lens.value,
    setLens: (value) => write({ key: LENS_PARAM, value: value === first.value ? null : value }),
    search,
    setSearch: (text) => write({ key: SEARCH_PARAM, value: text }),
    chips,
    visible,
    clear: () => setParams({}, { replace: true }),
  };
}

/**
 * A list's sort and its setter: the sort lives in the URL (`?sort=`, the first option when
 * absent or unknown), written with `replace` beside the lens and the search.
 */
export function useListSort<S extends string>(
  options: readonly [SortOption<S>, ...SortOption<S>[]],
): readonly [S, (sort: S) => void] {
  const [params, setParams] = useSearchParams();
  const sort = (options.find((o) => o.value === params.get(SORT_PARAM)) ?? options[0]).value;
  const setSort = (value: S) =>
    setParams((prev) => withParam(prev, { key: SORT_PARAM, value }), { replace: true });
  return [sort, setSort];
}

/**
 * How many rows of a list show, `page` at first and `page` more at a time: the number lives
 * in the URL (`?shown=`, `page` when absent or no number), written with `replace`.
 */
export function useShownRows(page: number): readonly [number, () => void] {
  const [params, setParams] = useSearchParams();
  const asked = params.get(SHOWN_PARAM) ?? "";
  const shown = /^[1-9]\d*$/.test(asked) ? Number(asked) : page;
  const showMore = () =>
    setParams((prev) => withParam(prev, { key: SHOWN_PARAM, value: String(shown + page) }), {
      replace: true,
    });
  return [shown, showMore];
}

function withParam(
  prev: URLSearchParams,
  { key, value }: { key: string; value: string | null },
): URLSearchParams {
  const next = new URLSearchParams(prev);
  if (value === null || value === "") {
    next.delete(key);
  } else {
    next.set(key, value);
  }
  return next;
}

function narrow<T, V extends string>({
  items,
  lenses,
  lens,
  search,
  nameOf,
}: {
  items: readonly T[] | undefined;
  lenses: readonly Lens<T, V>[];
  lens: Lens<T, V>;
  search: string;
  nameOf: ((item: T) => SearchedName) | undefined;
}): { chips: LensChip<V>[]; visible: T[] } {
  const query = nameQuery(search);
  const found = (items ?? []).filter(
    (item) => query === null || nameOf === undefined || query.match(nameOf(item)) !== null,
  );
  return {
    chips: lenses.map((l) => ({
      value: l.value,
      label: l.label,
      count: items === undefined ? null : found.filter(l.keeps).length,
    })),
    visible: found.filter(lens.keeps),
  };
}
