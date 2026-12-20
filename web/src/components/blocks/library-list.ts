export const HEAD_CELL = "h-10 px-3 text-caption font-medium text-muted-foreground";
export const TABLE_CELL = "h-14 px-3 py-0 text-body";
export const GROUP_CELL = "h-9 bg-secondary px-3 py-0 text-small font-semibold";
/** A row's title link, stretched over its whole row (the row is `relative`). */
export const ROW_LINK =
  "truncate font-medium outline-none after:absolute after:inset-0 focus-visible:after:ring-2 focus-visible:after:ring-ring focus-visible:after:ring-inset";

export interface SortOption<S extends string> {
  readonly value: S;
  readonly label: string;
}

/** The sort `raw` names among `options`, else the first. */
export function parseSort<S extends string>(
  options: readonly [SortOption<S>, ...SortOption<S>[]],
  raw: string | null,
): S {
  return (options.find((o) => o.value === raw) ?? options[0]).value;
}
