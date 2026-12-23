import { describe, expect, it } from "vitest";

import { makeReviewItem } from "@/test/fixtures";
import { chooseRow, type LinkedRow, type RowChoice } from "@/routes/admin/library/review-choice";

type Input = Parameters<typeof chooseRow>[0];

const FIRST = makeReviewItem({ id: 1 });
const SECOND = makeReviewItem({ id: 2 });
const THIRD = makeReviewItem({ id: 3 });

const READ: LinkedRow = { kind: "row", item: makeReviewItem({ id: 9 }), index: null };
const DECIDED: LinkedRow = { kind: "gone", decided: true };
const UNKNOWN: LinkedRow = { kind: "gone", decided: false };
const FAILED: LinkedRow = { kind: "failed", error: new Error("no answer"), retry: () => undefined };
const EMPTY: RowChoice = { kind: "empty" };

// Three listed folders, none named by the URL, none shown before and no link read yet.
const FRESH: Input = {
  listed: [FIRST, SECOND, THIRD],
  wanted: null,
  before: null,
  linked: { kind: "loading" },
};

const CASES: readonly [name: string, given: Partial<Input>, shows: RowChoice][] = [
  ["the oldest folder when the URL names none", {}, { kind: "row", item: FIRST, index: 0 }],
  [
    "the oldest folder again when the URL stops naming the one on screen",
    { before: { id: 2, listedAt: 1 } },
    { kind: "row", item: FIRST, index: 0 },
  ],
  ["nothing when no folder is listed or named", { listed: [] }, EMPTY],
  ["the listed folder the URL names", { wanted: 2 }, { kind: "row", item: SECOND, index: 1 }],
  [
    "the listed folder the URL names after another one",
    { wanted: 3, before: { id: 1, listedAt: 0 } },
    { kind: "row", item: THIRD, index: 2 },
  ],
  [
    "a linked folder at its place once the queue lists it",
    { wanted: 3, before: { id: 3, listedAt: null }, linked: DECIDED },
    { kind: "row", item: THIRD, index: 2 },
  ],
  ["a wait while an unlisted folder is read", { wanted: 9 }, { kind: "loading" }],
  ["a wait for a named folder when none is listed", { wanted: 9, listed: [] }, { kind: "loading" }],
  ["an unlisted folder with no place in the queue", { wanted: 9, linked: READ }, READ],
  ["that a linked folder was decided", { wanted: 9, linked: DECIDED }, DECIDED],
  ["that no folder has the link", { wanted: Number.NaN, linked: UNKNOWN }, UNKNOWN],
  [
    "that a folder linked from another one was decided",
    { wanted: 9, before: { id: 1, listedAt: 0 }, linked: DECIDED },
    DECIDED,
  ],
  ["why a linked folder could not be read", { wanted: 9, linked: FAILED }, FAILED],
  [
    "the folder that took the place of the one on screen",
    { wanted: 2, listed: [FIRST, THIRD], before: { id: 2, listedAt: 1 } },
    { kind: "row", item: THIRD, index: 1 },
  ],
  [
    "the new last folder when the last one left",
    { wanted: 3, listed: [FIRST, SECOND], before: { id: 3, listedAt: 2 } },
    { kind: "row", item: SECOND, index: 1 },
  ],
  [
    "nothing when the only folder left",
    { wanted: 1, listed: [], before: { id: 1, listedAt: 0 } },
    EMPTY,
  ],
  [
    "a linked folder still while it is read again",
    { wanted: 9, before: { id: 9, listedAt: null }, linked: READ },
    READ,
  ],
  [
    "the oldest folder once the linked one on screen was decided",
    { wanted: 9, before: { id: 9, listedAt: null }, linked: DECIDED },
    { kind: "row", item: FIRST, index: 0 },
  ],
  [
    "nothing once the linked one on screen was decided and none is listed",
    { wanted: 9, listed: [], before: { id: 9, listedAt: null }, linked: DECIDED },
    EMPTY,
  ],
  [
    "why the linked folder on screen could not be read again",
    { wanted: 9, before: { id: 9, listedAt: null }, linked: FAILED },
    FAILED,
  ],
];

describe("chooseRow", () => {
  it.each(CASES)("shows %s", (_name, given, shows) => {
    expect(chooseRow({ ...FRESH, ...given })).toEqual(shows);
  });
});
