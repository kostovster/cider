/** One of the lookups a search asks, and what it is said to search. */
export interface NamedLookup {
  readonly name: "Movie" | "Series" | "Artist" | "Album";
  readonly error: Error | null;
  readonly data: readonly unknown[] | undefined;
}

/** Why a search has no titles, or what its titles leave out; both `null` when all answered. */
export interface LookupFailure {
  readonly error: Error | null;
  readonly partialError: string | null;
}

/** What a failed lookup means for the search: `found` when another one brought a title. */
export function lookupFailure(lookups: readonly NamedLookup[], found: boolean): LookupFailure {
  const failed = lookups.find(({ error, data }) => error !== null && data === undefined);
  if (failed === undefined) {
    return { error: null, partialError: null };
  }
  return found
    ? {
        error: null,
        partialError: `${failed.name} search failed, so the results are partial.`,
      }
    : { error: failed.error, partialError: null };
}
