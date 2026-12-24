import { foldLetters } from "@/lib/fold";

/** The A–Z index's letters in order: `#` (digits, symbols, other scripts), then A to Z. */
export const INDEX_LETTERS = [
  "#",
  "A",
  "B",
  "C",
  "D",
  "E",
  "F",
  "G",
  "H",
  "I",
  "J",
  "K",
  "L",
  "M",
  "N",
  "O",
  "P",
  "Q",
  "R",
  "S",
  "T",
  "U",
  "V",
  "W",
  "X",
  "Y",
  "Z",
] as const;

export type IndexLetter = (typeof INDEX_LETTERS)[number];

const LEADING_THE = /^the\s+(?=\S)/i;

function indexName(name: string): string {
  return foldLetters(name.trim().replace(LEADING_THE, ""));
}

/** The index letter a name files under: its first letter after a leading The, accents dropped, else `#`. */
export function indexLetter(name: string): IndexLetter {
  const first = indexName(name).charAt(0).toUpperCase();
  return INDEX_LETTERS.find((letter) => letter === first) ?? "#";
}

/** Orders names as the index shows them: by index letter (`#` first), then by name after a leading The. */
export function compareForIndex(a: string, b: string): number {
  return (
    INDEX_LETTERS.indexOf(indexLetter(a)) - INDEX_LETTERS.indexOf(indexLetter(b)) ||
    indexName(a).localeCompare(indexName(b))
  );
}

/** Consecutive runs of `items` under each one's index letter, in the order given. */
export function groupByLetter<T>(
  items: readonly T[],
  name: (item: T) => string,
): { letter: IndexLetter; items: T[] }[] {
  const groups: { letter: IndexLetter; items: T[] }[] = [];
  for (const item of items) {
    const letter = indexLetter(name(item));
    const last = groups.at(-1);
    if (last?.letter === letter) {
      last.items.push(item);
    } else {
      groups.push({ letter, items: [item] });
    }
  }
  return groups;
}
