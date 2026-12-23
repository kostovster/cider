import { describe, expect, it } from "vitest";

import { anotherCopySearch, commonFolder, deleteFileMessage } from "@/lib/deleteFile";

describe("deleteFileMessage", () => {
  const nothing = { blocklisted: false, barred_for_track: false, blocklist_unresolved: false };
  const blocked = { ...nothing, blocklisted: true };
  const forTheSong = { ...nothing, barred_for_track: true };
  // The operator asked for the release to be blocked and none was found; a message that
  // reads like success would be the silent no-op.
  const unresolved = { ...nothing, blocklist_unresolved: true };

  it.each([
    ["delete", nothing, "File deleted"],
    ["delete", blocked, "File deleted; the release it came from won't be downloaded again"],
    [
      "delete",
      forTheSong,
      "File deleted; the release it came from won't be downloaded for this song again",
    ],
    ["get_another", forTheSong, "File deleted, searching for another copy"],
    [
      "delete",
      unresolved,
      "File deleted, but no completed download could be tied to it, so nothing was blocked",
    ],
    ["get_another", blocked, "File deleted, searching for another copy"],
    [
      "get_another",
      unresolved,
      "File deleted, searching for another copy. No download could be tied to it, so the same release may come back",
    ],
  ] as const)("for %s with %j reads %j", (purpose, outcome, message) => {
    expect(deleteFileMessage(outcome, purpose)).toBe(message);
  });
});

describe("anotherCopySearch", () => {
  it.each([
    [0, "Searches for one now"],
    [1, "Searches for one now, and for the album’s 1 missing track"],
    [10, "Searches for one now, and for the album’s 10 missing tracks"],
  ])("beside %i missing tracks reads %j", (missingTracks, words) => {
    expect(anotherCopySearch(missingTracks)).toBe(words);
  });
});

describe("commonFolder", () => {
  it("is a lone file's folder", () => {
    expect(commonFolder(["/library/movies/Wildwood (2025)/Wildwood.mkv"])).toBe(
      "/library/movies/Wildwood (2025)",
    );
  });

  it("is the folder every file sits under, discs included", () => {
    expect(
      commonFolder([
        "/library/music/Sun Ra/Space Is the Place/CD1/01.flac",
        "/library/music/Sun Ra/Space Is the Place/CD2/01.flac",
      ]),
    ).toBe("/library/music/Sun Ra/Space Is the Place");
  });

  it("stops at a name two folders only start alike", () => {
    expect(commonFolder(["/library/tv/Mob/a.mkv", "/library/tv/MobLand/b.mkv"])).toBe(
      "/library/tv",
    );
  });

  it("is the root for files with nothing else in common, and null for none", () => {
    expect(commonFolder(["/a/x.mkv", "/b/y.mkv"])).toBe("/");
    expect(commonFolder([])).toBeNull();
  });
});
