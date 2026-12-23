import { describe, expect, it } from "vitest";

import { BLOCKLISTED, CANT_EDIT, factChip } from "@/lib/status/chip";
import { word } from "@/test/status";

describe("the fixed chips", () => {
  it("names each with its tone", () => {
    const chips = [BLOCKLISTED, factChip("missing", "No indexer enabled"), CANT_EDIT];
    expect(chips.map(word)).toEqual([
      { tone: "failed", word: "Blocklisted" },
      { tone: "missing", word: "No indexer enabled" },
      { tone: "failed", word: "Can't edit" },
    ]);
  });
});
