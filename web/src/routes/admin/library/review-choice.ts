import type { ReviewItemView } from "@/lib/api";

/** What the read of one folder by its id answered; `decided` when it was adopted or skipped. */
export type LinkedRow =
  | { kind: "row"; item: ReviewItemView; index: null }
  | { kind: "loading" }
  | { kind: "gone"; decided: boolean }
  | { kind: "failed"; error: Error; retry: () => void };

/** What the screen shows; `index` is the folder's place in the queue, `null` where it is not listed. */
export type RowChoice =
  LinkedRow | { kind: "row"; item: ReviewItemView; index: number } | { kind: "empty" };

/** The folder last on screen and where the queue listed it then, `null` where it did not. */
export interface ShownRow {
  id: number;
  listedAt: number | null;
}

interface ChoiceInput {
  listed: readonly ReviewItemView[];
  // The id the URL names.
  wanted: number | null;
  before: ShownRow | null;
  linked: LinkedRow;
}

function queueIndex({ listed, wanted, before, linked }: ChoiceInput): number | null {
  if (wanted === null) return 0;
  const found = listed.findIndex((row) => row.id === wanted);
  if (found >= 0) return found;
  if (before?.id !== wanted) return null;
  if (before.listedAt !== null) return Math.max(Math.min(before.listedAt, listed.length - 1), 0);
  return linked.kind === "gone" ? 0 : null;
}

/**
 * The folder to show: the one the URL names, else the oldest. One that leaves the queue
 * while on screen hands over to the folder now in its place, the last one to the new last,
 * a linked one to the oldest. `linked` answers only for a named folder that is neither listed
 * nor just left the queue.
 */
export function chooseRow(input: ChoiceInput): RowChoice {
  const index = queueIndex(input);
  if (index === null) return input.linked;
  const item = input.listed[index];
  return item === undefined ? { kind: "empty" } : { kind: "row", item, index };
}
