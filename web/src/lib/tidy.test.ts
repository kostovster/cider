import { describe, expect, it } from "vitest";

import { leftOutWords, stayWords } from "@/lib/tidy";
import { EVERY_STAY_REASON } from "@/test/mockups/library-layout";

describe("stayWords", () => {
  it("says of each reason, in one line without a colon, why an album stays", () => {
    expect(EVERY_STAY_REASON.map(stayWords)).toEqual([
      "cider does not know 02 Paper Boats.mp3 and 1 more song",
      "cider does not know 05 - Lamplight.mp3",
      "cider does not know 03 - Undertow (Night Mix).mp3 and 3 more songs",
      "3 songs carry the title of another song of this album",
      "07 - Echo.flac carries the title of another song of this album",
      "cider is still looking up the artists of 14 songs",
      "cider is still looking up the artist of 1 song",
      "two songs would both be named 03 - Interlude.flac",
      "another file already has the name 01 - Intro.flac",
      "the new name 11 - The Longest Song Name Anyone Ever Gave a Song.flac is too long",
      "09 - Gone.mp3 is not on the disk",
      "02 - Shortcut.flac is a link, not a file",
      "/downloads/old/Moons/01 - Moons.flac is in none of your library folders",
      "/music2/Anna Vale/Slow Ferry/01 - Slow Ferry.flac is in another library folder than its artist",
      "the disk did not let cider rename 01 - Low Tide.flac",
      "cider could not read its files",
      "it changed while cider was moving it",
    ]);
  });
});

describe("leftOutWords", () => {
  it.each([
    ["missing", "is left out, cider can't find it"],
    ["no_access", "is left out, cider can't open it"],
    ["read_only", "is left out, cider can't write to it"],
    ["case_blind", "is left out, its disk does not tell upper from lower case"],
  ] as const)("says why a %s library folder is left out", (reason, words) => {
    expect(leftOutWords(reason)).toBe(words);
  });
});
