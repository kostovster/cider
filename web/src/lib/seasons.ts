import { formatList } from "@/lib/format";

/** The season number the metadata providers give a series' specials. */
export const SPECIALS = 0;

/** One season's name: "Specials" for season 0, else "Season N". */
export function seasonName(number: number): string {
  return number === SPECIALS ? "Specials" : `Season ${number}`;
}

/** Ascending season numbers named as one phrase: "Seasons 1, 2 and 3", "Season 1 and Specials". */
export function seasonsName(numbers: readonly number[]): string {
  const regular = numbers.filter((number) => number !== SPECIALS);
  const specials = numbers.includes(SPECIALS) ? [seasonName(SPECIALS)] : [];
  const [first, ...rest] = regular;
  if (first === undefined) {
    return formatList(specials);
  }
  const lead = rest.length === 0 ? seasonName(first) : `Seasons ${first}`;
  return formatList([lead, ...rest.map(String), ...specials]);
}
