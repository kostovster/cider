import { foldLetters } from "@/lib/fold";

/** How well a name answers what was typed, the best first. */
export type NameMatch = "exact" | "starts" | "words";

/** A stored title with what else names it: its other title, or its artist. */
export type SearchedName =
  | { readonly title: string; readonly also?: string | null | undefined }
  | { readonly title: string; readonly credit: string };

/** What was typed, ready to be compared with stored names. */
export interface NameQuery {
  /**
   * How well `name` answers, or `null` when it does not: the typed words stand in it as one
   * run, or each begins one of its words. Accents, case, punctuation and apostrophes never
   * count, and `&` reads as `and`.
   */
  readonly match: (name: SearchedName) => NameMatch | null;
}

const APOSTROPHES = /['\u2018\u2019`\u02BC]/gu;
const BETWEEN_WORDS = /[^\p{Alphabetic}\p{N}]+/gu;
const LEADING_THE = "the ";

/** `name` as names are compared: "Too Many T’s" → "too many ts". One of symbols alone stays as written. */
export function foldName(name: string): string {
  const words = foldLetters(name.normalize("NFKD"))
    .replace(APOSTROPHES, "")
    .toLowerCase()
    .replaceAll("&", " and ")
    .replace(BETWEEN_WORDS, " ")
    .trim();
  return words === "" ? name.trim().toLowerCase() : words;
}

/** The query `typed` asks, or `null` when it is blank. */
export function nameQuery(typed: string): NameQuery | null {
  const folded = foldName(typed);
  return folded === "" ? null : { match: (name) => matchFolded(folded, name) };
}

function matchFolded(typed: string, name: SearchedName): NameMatch | null {
  const title = foldName(name.title);
  const credit = "credit" in name ? foldName(name.credit) : null;
  const also = "also" in name && name.also != null ? foldName(name.also) : null;
  const names = [title, also, credit].filter((own) => own !== null);
  if (!holds(typed, names)) {
    return null;
  }
  const exact = [
    title,
    also,
    ...(credit === null ? [] : [`${credit} ${title}`, `${title} ${credit}`]),
  ];
  if (exact.includes(typed)) {
    return "exact";
  }
  const starts = [title, also].some(
    (own) =>
      own !== null &&
      (own.startsWith(typed) ||
        (own.startsWith(LEADING_THE) && own.startsWith(typed, LEADING_THE.length))),
  );
  return starts ? "starts" : "words";
}

function holds(typed: string, names: readonly string[]): boolean {
  if (names.some((name) => name.includes(typed))) {
    return true;
  }
  const words = names.flatMap((name) => name.split(" "));
  return typed.split(" ").every((word) => words.some((own) => own.startsWith(word)));
}

const RANK: Readonly<Record<NameMatch, number>> = { exact: 0, starts: 1, words: 2 };

/** `items` with the exactly named first, then those starting as typed, then the rest, each in its order. */
export function byMatch<T>(
  items: readonly T[],
  { query, nameOf }: { query: NameQuery | null; nameOf: (item: T) => SearchedName },
): T[] {
  const rank = (item: T) => RANK[query?.match(nameOf(item)) ?? "words"];
  return items
    .map((item) => ({ item, rank: rank(item) }))
    .sort((a, b) => a.rank - b.rank)
    .map(({ item }) => item);
}

/** The two lists taken in turn, `first` leading, then what is left of the longer one. */
export function inTurn<T>(first: readonly T[], second: readonly T[]): T[] {
  return Array.from({ length: Math.max(first.length, second.length) }, (_, i) => [
    ...first.slice(i, i + 1),
    ...second.slice(i, i + 1),
  ]).flat();
}
