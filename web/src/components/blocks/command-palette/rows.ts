import { pickKey, type MusicGroup } from "@/lib/addTitle";
import type { AddPick } from "@/store/add-title";

/** A row's small line: the parts that say something. */
export function caption(...parts: (string | number | null | undefined)[]): string {
  return parts.filter((part) => part !== null && part !== undefined && part !== "").join(" · ");
}

/** The value of a looked-up title's row. */
export function pickValue(pick: AddPick): string {
  return `pick-${pickKey(pick)}`;
}

/** The value of the row that shows all of a MusicBrainz group. */
export function wholeValue(kind: MusicGroup["kind"]): string {
  return `whole-${kind}`;
}
