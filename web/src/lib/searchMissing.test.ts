import { describe, expect, it } from "vitest";

import { searchMissingFailed, searchNotice, type SearchMissingTarget } from "@/lib/searchMissing";
import { makeSearchMissingView as tally } from "@/test/fixtures";

const FILM = { kind: "movie", id: 1, title: "Viktor", seeks: "file" } as const;
const HELD_FILM = {
  kind: "movie",
  id: 2,
  title: "Caught Stealing",
  seeks: "better_copy",
} as const;
const SERIES = { kind: "series", id: 3, title: "MobLand" } as const;
const ARTIST = { kind: "artist", id: 4, title: "Kaskade" } as const;
const ALBUM = { kind: "album", id: 5, title: "4 AM" } as const;

const FOUND = [
  [FILM, { considered: 1, grabbed: 1 }, "Downloading “Viktor”"],
  [HELD_FILM, { considered: 1, grabbed: 1 }, "Downloading a better copy of “Caught Stealing”"],
  [SERIES, { considered: 3, grabbed: 2 }, "Downloading 2 releases for “MobLand”"],
  [SERIES, { considered: 1, grabbed: 1 }, "Downloading 1 release for “MobLand”"],
  [ARTIST, { considered: 3, grabbed: 2 }, "Downloading 2 albums by Kaskade"],
  [ARTIST, { considered: 1, grabbed: 1 }, "Downloading 1 album by Kaskade"],
  [ALBUM, { considered: 1, grabbed: 1 }, "Downloading “4 AM”"],
  [
    SERIES,
    { considered: 4, grabbed: 2, unreached: 12 },
    "Downloading 2 releases for “MobLand”. The other 12 searches run in the background.",
  ],
  [
    SERIES,
    { considered: 4, grabbed: 1, unreached: 1 },
    "Downloading 1 release for “MobLand”. The other search runs in the background.",
  ],
  [
    ARTIST,
    { considered: 4, grabbed: 2, unreached: 3 },
    "Downloading 2 albums by Kaskade. The other 3 albums are searched in the background.",
  ],
  [
    ARTIST,
    { considered: 4, grabbed: 2, unreached: 1 },
    "Downloading 2 albums by Kaskade. The other album is searched in the background.",
  ],
] as const;

const NOTHING_FOUND = [
  [FILM, { considered: 1 }, "Nothing found for “Viktor”"],
  [HELD_FILM, { considered: 1 }, "No better copy of “Caught Stealing” found"],
  [SERIES, { considered: 2 }, "Nothing found for “MobLand”"],
  [ARTIST, { considered: 2 }, "Nothing found for “Kaskade”"],
  [ALBUM, { considered: 1 }, "Nothing found for “4 AM”"],
  [
    SERIES,
    { considered: 2, errored: 1, unreached: 12 },
    "Nothing found for “MobLand” yet. The other 12 searches run in the background.",
  ],
  [
    SERIES,
    { considered: 2, unreached: 1 },
    "Nothing found for “MobLand” yet. The other search runs in the background.",
  ],
  [
    ARTIST,
    { considered: 2, errored: 1, unreached: 3 },
    "Nothing found for “Kaskade” yet. The other 3 albums are searched in the background.",
  ],
  [SERIES, { considered: 0, unreached: 5 }, "“MobLand” is searched in the background"],
  [ARTIST, { considered: 0, unreached: 1 }, "“Kaskade” is searched in the background"],
  [ALBUM, { considered: 0, unreached: 1 }, "“4 AM” is searched in the background"],
  [FILM, { considered: 0 }, "Nothing left to search for “Viktor”"],
  [ALBUM, { considered: 0 }, "Nothing left to search for “4 AM”"],
] as const;

describe("searchNotice", () => {
  it.each(FOUND)("says what the search of %o found: %o", (target, result, text) => {
    expect(searchNotice(target, tally(result))).toEqual({ found: true, text });
  });

  it.each(NOTHING_FOUND)("says that the search of %o found nothing: %o", (target, result, text) => {
    expect(searchNotice(target, tally(result))).toEqual({ found: false, text });
  });

  it("says nothing in green unless something was found", () => {
    const targets: readonly SearchMissingTarget[] = [FILM, HELD_FILM, SERIES, ARTIST, ALBUM];
    const counts = [0, 1, 3];
    const found = targets.flatMap((target) =>
      counts.flatMap((considered) =>
        counts.flatMap((unreached) =>
          counts.map((grabbed) => [
            grabbed > 0,
            searchNotice(target, tally({ considered, unreached, grabbed })).found,
          ]),
        ),
      ),
    );

    expect(found.filter(([expected, actual]) => expected !== actual)).toEqual([]);
  });
});

describe("searchMissingFailed", () => {
  it("fails a movie run on any error, a series or artist run only when nothing was grabbed", () => {
    expect(searchMissingFailed("movie", tally({ errored: 1 }))).toBe(true);
    expect(searchMissingFailed("series", tally({ errored: 1, grabbed: 1 }))).toBe(false);
    expect(searchMissingFailed("artist", tally({ errored: 1 }))).toBe(true);
    expect(searchMissingFailed("series", tally({}))).toBe(false);
  });

  it("never fails a series or artist run that ran out of time with searches left for the background search", () => {
    expect(searchMissingFailed("series", tally({ errored: 1, unreached: 12 }))).toBe(false);
    expect(searchMissingFailed("artist", tally({ errored: 1, unreached: 3 }))).toBe(false);
  });
});
