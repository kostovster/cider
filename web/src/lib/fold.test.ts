import { describe, expect, it } from "vitest";

import { foldLetters } from "@/lib/fold";

describe("foldLetters", () => {
  it.each([
    ["Lindstrøm", "Lindstrom"],
    ["Röyksopp", "Royksopp"],
    ["ÆØŒẞÐÞŁIĐĦŦ", "AEOOESSDTHLIDHT"],
    ["æøœßðþłıđħŧ", "aeooessdthlidht"],
    ["Ǿre", "Ore"],
    ["Амели 千と千尋 '98", "Амели 千と千尋 '98"],
  ])("folds %s to %s", (text, folded) => {
    expect(foldLetters(text)).toBe(folded);
  });

  it("leaves a folded text as it is", () => {
    const once = foldLetters("Þórir Łukasz Ħ");

    expect(foldLetters(once)).toBe(once);
  });
});
