import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { describe, expect, it } from "vitest";

import { byMatch, foldName, inTurn, nameQuery, type NameMatch } from "@/lib/names";

interface SharedCases {
  readonly folds: readonly (readonly [string, string])[];
  readonly matches: readonly {
    readonly typed: string;
    readonly title: string;
    readonly original?: string;
    readonly credit?: string;
    readonly match: NameMatch | null;
  }[];
}

// The cases the server's own rule is held to, so the two never drift apart.
const CASES = JSON.parse(
  readFileSync(
    resolve(import.meta.dirname, "../../../crates/cider-core/tests/name_search_cases.json"),
    "utf8",
  ),
) as SharedCases;

function matchOf(typed: string, title: string): NameMatch | null | undefined {
  return nameQuery(typed)?.match({ title });
}

describe("the cases shared with the server", () => {
  it.each(CASES.folds)("folds %j to %j", (name, folded) => {
    expect(foldName(name)).toBe(folded);
  });

  it.each(CASES.folds)("leaves %j as it is once folded", (name) => {
    expect(foldName(foldName(name))).toBe(foldName(name));
  });

  it.each(CASES.matches)(
    "matches $typed against $title as $match",
    ({ typed, title, original, credit, match }) => {
      const name = credit === undefined ? { title, also: original } : { title, credit };

      expect(nameQuery(typed)?.match(name)).toBe(match);
    },
  );

  it.each(CASES.folds)("finds %j typed whole as an exact match", (name) => {
    expect(matchOf(name, name)).toBe("exact");
  });
});

describe("nameQuery", () => {
  it.each(["", "  \t"])("asks nothing for %j", (typed) => {
    expect(nameQuery(typed)).toBeNull();
  });
});

describe("byMatch", () => {
  const nameOf = (title: string) => ({ title });

  it("puts exact names first, then those starting so, and keeps the rest in their order", () => {
    const titles = ["Dune Drifter", "Children of Dune", "Dune", "Arrakis", "Dune: Part Two"];

    expect(byMatch(titles, { query: nameQuery("dune"), nameOf })).toEqual([
      "Dune",
      "Dune Drifter",
      "Dune: Part Two",
      "Children of Dune",
      "Arrakis",
    ]);
  });

  it("keeps the order of a list nothing was typed for", () => {
    expect(byMatch(["b", "a"], { query: nameQuery(""), nameOf })).toEqual(["b", "a"]);
  });
});

describe("inTurn", () => {
  it("takes the two lists in turn, then what is left of the longer one", () => {
    expect([inTurn([1, 3, 5, 6], [2, 4]), inTurn([], [1, 2])]).toEqual([
      [1, 2, 3, 4, 5, 6],
      [1, 2],
    ]);
  });
});
