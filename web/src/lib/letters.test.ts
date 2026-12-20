import { describe, expect, it } from "vitest";

import { compareForIndex, groupByLetter, indexLetter } from "@/lib/letters";

describe("indexLetter", () => {
  it.each([
    ["Sun Ra", "S"],
    ["blu", "B"],
    ["Röyksopp", "R"],
    ["Ólafur Arnalds", "O"],
    ["2 Bears", "#"],
    ["6th Borough Project", "#"],
    ["千と千尋の神隠し", "#"],
    ["Амели", "#"],
    ["", "#"],
  ])("files %j under %s", (name, letter) => {
    expect(indexLetter(name)).toBe(letter);
  });
});

describe("compareForIndex", () => {
  it("puts the # names first, then each letter in name order", () => {
    const names = ["Zenith", "Ψυχώ", "Aquanote", "20syl", "artemis", "Blu"];

    expect([...names].sort(compareForIndex)).toEqual([
      "20syl",
      "Ψυχώ",
      "Aquanote",
      "artemis",
      "Blu",
      "Zenith",
    ]);
  });
});

describe("groupByLetter", () => {
  it("runs the sorted names into one group per letter", () => {
    const groups = groupByLetter(["2 Bears", "20syl", "Actraiser", "Adam F", "Blu"], (n) => n);

    expect(groups).toEqual([
      { letter: "#", items: ["2 Bears", "20syl"] },
      { letter: "A", items: ["Actraiser", "Adam F"] },
      { letter: "B", items: ["Blu"] },
    ]);
  });

  it("has no group for an empty list", () => {
    expect(groupByLetter([], (n: string) => n)).toEqual([]);
  });
});
