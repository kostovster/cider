import { describe, expect, it } from "vitest";

import { commonFolder, deleteFileMessage } from "@/lib/deleteFile";

describe("deleteFileMessage", () => {
  it("reports a plain delete when the caller did not opt in", () => {
    expect(deleteFileMessage({ blocklisted: false, blocklist_unresolved: false })).toBe(
      "File deleted",
    );
  });

  it("reports that the release was blocked", () => {
    expect(deleteFileMessage({ blocklisted: true, blocklist_unresolved: false })).toBe(
      "File deleted; the release it came from won't be downloaded again",
    );
  });

  it("says nothing was blocked when the opt-in resolved no download", () => {
    // The operator ticked the box; a message that reads like success would be
    // the silent no-op.
    expect(deleteFileMessage({ blocklisted: false, blocklist_unresolved: true })).toBe(
      "File deleted, but no completed download could be tied to it, so nothing was blocked",
    );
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
