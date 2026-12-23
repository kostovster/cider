import { useEffect, useRef } from "react";
import { skipToken, useQuery } from "@tanstack/react-query";
import { useSearchParams } from "react-router";

import { api, ApiError, isNotFound } from "@/lib/api";
import type { ReviewItemView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { itemSearch } from "@/lib/scanReview";
import {
  chooseRow,
  type LinkedRow,
  type RowChoice,
  type ShownRow,
} from "@/routes/admin/library/review-choice";

// A linked row that is no longer pending answers this status.
const DECIDED = 409;
const NO_LINKED_ROW = -1;

/**
 * The moves to the folders beside the one shown; `null` at an end of the listed folders, and
 * both `null` for a linked folder the queue does not list.
 */
export interface Neighbours {
  previous: (() => void) | null;
  next: (() => void) | null;
}

const NO_NEIGHBOURS: Neighbours = { previous: null, next: null };

/**
 * What the screen shows; `place` is a folder's place in words, "2 of 5", or the screen's title
 * for a linked folder the queue does not list.
 */
export type Selection =
  | Exclude<RowChoice, { kind: "row" }>
  | { kind: "row"; item: ReviewItemView; place: string; neighbours: Neighbours };

function useLinkedRow(wanted: number | null): LinkedRow {
  const id = wanted !== null && Number.isSafeInteger(wanted) ? wanted : null;
  const linked = useQuery({
    queryKey: queryKeys.scanReviewItem(id ?? NO_LINKED_ROW),
    queryFn: id === null ? skipToken : ({ signal }) => api.getScanReviewItem(id, signal),
  });
  if (wanted !== null && id === null) return { kind: "gone", decided: false };
  if (linked.isError) {
    const { error } = linked;
    if (isNotFound(error)) return { kind: "gone", decided: false };
    if (error instanceof ApiError && error.status === DECIDED)
      return { kind: "gone", decided: true };
    return { kind: "failed", error, retry: () => void linked.refetch() };
  }
  if (linked.data === undefined) return { kind: "loading" };
  return { kind: "row", item: linked.data, index: null };
}

type SetParams = ReturnType<typeof useSearchParams>[1];

function selectRow(setParams: SetParams, id: number): void {
  setParams(new URLSearchParams(itemSearch(id)), { replace: true });
}

interface Queue {
  listed: readonly ReviewItemView[];
  total: number;
  setParams: SetParams;
}

function selectionOf(choice: RowChoice, { listed, total, setParams }: Queue): Selection {
  if (choice.kind !== "row") return choice;
  const { item, index } = choice;
  if (index === null) {
    return { kind: "row", item, place: "Scan review", neighbours: NO_NEIGHBOURS };
  }
  const neighbourAt = (at: number) => {
    const row = listed[at];
    return row ? () => selectRow(setParams, row.id) : null;
  };
  return {
    kind: "row",
    item,
    place: `${index + 1} of ${formatCount(total)}`,
    neighbours: { previous: neighbourAt(index - 1), next: neighbourAt(index + 1) },
  };
}

/**
 * The folder the URL's `item` selects among `items`, read by its id where they do not list
 * it; `items` is `undefined` until the queue is read. Writes the URL when a folder that left
 * the queue hands over to another.
 */
export function useQueueSelection(
  items: readonly ReviewItemView[] | undefined,
  total: number,
): Selection {
  const [params, setParams] = useSearchParams();
  const shown = useRef<ShownRow | null>(null);
  const raw = params.get("item");
  const wanted = raw === null ? null : Number(raw);
  const listed = items ?? [];
  const asked = { listed, wanted, before: shown.current };
  // Still a wait with nothing read: only the folder's own read can answer.
  const unlisted = chooseRow({ ...asked, linked: { kind: "loading" } }).kind === "loading";
  const linked = useLinkedRow(items !== undefined && unlisted ? wanted : null);
  const choice = chooseRow({ ...asked, linked });
  const onScreen = choice.kind === "row" ? choice.item : undefined;
  const index = choice.kind === "row" ? choice.index : null;
  const handedOver = index !== null && wanted !== null && onScreen?.id !== wanted;
  useEffect(() => {
    if (onScreen === undefined) return;
    shown.current = { id: onScreen.id, listedAt: index };
    if (handedOver) selectRow(setParams, onScreen.id);
  }, [onScreen, index, handedOver, setParams]);
  return selectionOf(choice, { listed, total, setParams });
}
