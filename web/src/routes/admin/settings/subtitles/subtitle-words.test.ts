import { describe, expect, it } from "vitest";

import type { SubtitlesView } from "@/lib/api";
import { lacking, makeSubtitles, makeSubtitlesWorking, SAVED_SUBTITLES } from "@/test/fixtures";
import {
  lackingWords,
  leftToMake,
  phoneWords,
  planWords,
  stageWords,
  workWords,
} from "@/routes/admin/settings/subtitles/subtitle-words";

const NOTHING_LACKS = [lacking("es", 0, 0), lacking("bg", 0, 0)];

describe("leftToMake", () => {
  it("adds up the languages chosen, the titles to listen to only with a listening model", () => {
    const counts = [lacking("en", 14), lacking("es", 105), lacking("bg", 126)];

    expect([
      leftToMake(counts, ["es", "bg"], true),
      leftToMake(counts, ["es", "bg"], false),
      leftToMake(counts, ["en"], false),
      leftToMake(counts, [], true),
    ]).toEqual([231, 203, 0, 0]);
  });

  it("leaves out the titles with no English at all", () => {
    expect(
      leftToMake([{ language: "es", lacking: 9, from_text: 5, from_sound: 1 }], ["es"], true),
    ).toBe(6);
  });
});

describe("lackingWords", () => {
  it.each([
    [0, "0 titles lack it"],
    [1, "1 title lacks it"],
    [1204, "1,204 titles lack it"],
  ])("%i", (count, words) => {
    const view = makeSubtitles({ languages: [lacking("de", count, 0)] });
    expect(lackingWords(view, "de")).toBe(words);
  });

  it("says nothing before the first title was looked at, and 0 in an empty library", () => {
    const none = [lacking("de", 0, 0)];
    expect([
      lackingWords(makeSubtitles({ languages: none, looked: 0 }), "de"),
      lackingWords(makeSubtitles({ languages: none, looked: 0, videos: 0 }), "de"),
    ]).toEqual(["", "0 titles lack it"]);
  });
});

describe("planWords", () => {
  it.each([
    {
      name: "many",
      count: 231,
      fromSound: 14,
      listening: true,
      expected: "231 subtitles to make. 14 titles have no English text and are heard first.",
    },
    {
      name: "many, none to be heard",
      count: 231,
      fromSound: 14,
      listening: false,
      expected: "217 subtitles to make. 14 titles have no English text and are skipped.",
    },
    { name: "one", count: 1, fromSound: 0, listening: true, expected: "1 subtitle to make." },
    {
      name: "one heard",
      count: 1,
      fromSound: 1,
      listening: true,
      expected: "1 subtitle to make. 1 title has no English text and is heard first.",
    },
    {
      name: "one skipped",
      count: 1,
      fromSound: 1,
      listening: false,
      expected: "0 subtitles to make. 1 title has no English text and is skipped.",
    },
    { name: "none", count: 0, fromSound: 0, listening: true, expected: "Nothing is missing." },
  ])("$name", ({ count, fromSound, listening, expected }) => {
    const view = makeSubtitles({ languages: [lacking("es", count, fromSound)] });
    const plan = planWords(view, ["es"], listening);
    expect([plan?.lead, plan?.rest].join(" ").trim()).toBe(expected);
  });

  it("counts a title without English text once, however many languages lack it", () => {
    expect(planWords(makeSubtitles(), ["es", "bg"], true)).toEqual({
      lead: "231 subtitles to make.",
      rest: "14 titles have no English text and are heard first.",
    });
  });

  it("says how far the reading is while titles are still looked at", () => {
    expect(planWords(makeSubtitles({ looked: 40 }), ["es"], true)).toEqual({
      lead: "",
      rest: "Reading your files, 40 of 131 so far.",
    });
  });

  it("says nothing with no language ticked, a title in the making or the programs missing", () => {
    expect([
      planWords(makeSubtitles(), [], true),
      planWords(makeSubtitlesWorking(), ["es"], true),
      planWords(makeSubtitles({ tools_missing: true }), ["es"], true),
    ]).toEqual([null, null, null]);
  });
});

describe("workWords", () => {
  const SILENT: SubtitlesView["models"] = {
    state: "not_answering",
    since: 1_798_625_000,
    reason: "The models did not answer in time.",
  };

  it.each([
    ["at work", {}, "43 made · 188 left"],
    ["the models silent", { models: SILENT }, "43 made · 188 left · waits for the models"],
    ["nothing in the making", { now: null }, "43 made · 188 left · some are tried again later"],
    [
      "nothing in the making, the models silent",
      { now: null, models: SILENT },
      "43 made · 188 left · waits for the models",
    ],
    ["still reading the files", { now: null, looked: 40 }, "43 made · 188 left"],
    ["the models not asked yet", { now: null, models: null }, "43 made · 188 left"],
  ] as const)("%s", (_, change, words) => {
    expect(workWords(makeSubtitlesWorking(change), 188)).toBe(words);
  });
});

describe("stageWords", () => {
  it("names the language with its bar once lines are translated, and no bar before", () => {
    expect([
      stageWords({ stage: "reading" }),
      stageWords({ stage: "listening" }),
      stageWords({ stage: "translating", language: "bg", done: 480, total: 1085 }),
      stageWords({ stage: "translating", language: "es", done: 0, total: 1 }),
    ]).toEqual([
      { word: "Reading its English text", progress: null },
      { word: "Listening to its sound", progress: null },
      {
        word: "Bulgarian · 44%",
        progress: { fraction: 480 / 1085, figure: "480 of 1,085 lines" },
      },
      { word: "Spanish · 0%", progress: { fraction: 0, figure: "0 of 1 line" } },
    ]);
  });
});

describe("phoneWords", () => {
  const OFF = { ...SAVED_SUBTITLES, make_subtitles: false };
  const NO_LISTENING = { ...SAVED_SUBTITLES, listening_model: null };

  it.each([
    ["off, whatever is left", OFF, makeSubtitlesWorking(), "Off"],
    ["at work", SAVED_SUBTITLES, makeSubtitlesWorking(), "Making subtitles · 188 left"],
    [
      "nothing lacking",
      SAVED_SUBTITLES,
      makeSubtitles({ languages: NOTHING_LACKS }),
      "On · nothing is missing",
    ],
    ["the counts not read", SAVED_SUBTITLES, undefined, "On"],
    ["the programs missing", SAVED_SUBTITLES, makeSubtitles({ tools_missing: true }), "On"],
    [
      "nothing found lacking yet",
      SAVED_SUBTITLES,
      makeSubtitles({ languages: NOTHING_LACKS, looked: 40 }),
      "On",
    ],
    [
      "only titles it skips",
      NO_LISTENING,
      makeSubtitles({ languages: [lacking("es", 14), lacking("bg", 14)] }),
      "On",
    ],
  ])("%s", (_, saved, view, words) => {
    expect(phoneWords(saved, view)).toBe(words);
  });
});
