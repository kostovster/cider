/** The A–Z index's letters in order: `#` (digits, symbols, other scripts), then A to Z. */
export const INDEX_LETTERS = ["#", ..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"] as const;

export type IndexLetter = (typeof INDEX_LETTERS)[number];

const LATIN = /^[A-Z]$/;

/** The index letter a sort name files under: its first letter, accents dropped, else `#`. */
export function indexLetter(sortName: string): IndexLetter {
  const first = sortName.trim().normalize("NFD").charAt(0).toUpperCase();
  return LATIN.test(first) ? (first as IndexLetter) : "#";
}

/** Orders sort names as the index shows them: by index letter (`#` first), then by name. */
export function compareForIndex(a: string, b: string): number {
  return (
    INDEX_LETTERS.indexOf(indexLetter(a)) - INDEX_LETTERS.indexOf(indexLetter(b)) ||
    a.localeCompare(b)
  );
}

/** Consecutive runs of `items` under each one's index letter, in the order given. */
export function groupByLetter<T>(
  items: readonly T[],
  sortName: (item: T) => string,
): { letter: IndexLetter; items: T[] }[] {
  const groups: { letter: IndexLetter; items: T[] }[] = [];
  for (const item of items) {
    const letter = indexLetter(sortName(item));
    const last = groups.at(-1);
    if (last?.letter === letter) {
      last.items.push(item);
    } else {
      groups.push({ letter, items: [item] });
    }
  }
  return groups;
}
