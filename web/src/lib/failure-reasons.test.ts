import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

import { failureLabel, triedSentence } from "@/lib/failure-reasons";
import { upperFirst } from "@/lib/format";

// One of each reason the server can store, held to its own list there.
const STORED_BY_THE_SERVER = JSON.parse(
  readFileSync(
    resolve(import.meta.dirname, "../../../crates/cider-core/tests/failure_reasons.json"),
    "utf8",
  ),
) as readonly string[];

const SONG = "the download holds no copy of the wanted track";
const SONGS =
  "completed download imported no new files across repeated ticks while its album still wanted tracks";
const WRONG_MUSIC = "completed download matched no track of its album";
const REFUSED = "download client reported an error: no file transferred: 7 rejected by the peer";
const BROKE = "3 of 12 files did not transfer: 2 timed out, 1 failed";
const DEAD_POST =
  "download client reported an error: Aborted, cannot be completed - https://sabnzbd.org/<redacted>";
const UNKNOWN = "a reason no writer is known to write";

// Each sentence a writer stores, what it says of one release, and of one, two, three and
// the newest of several copies.
const REASONS: readonly (readonly [
  reason: string,
  label: string,
  one: string,
  two: string,
  three: string,
  last: string,
])[] = [
  [
    SONG,
    "Didn't have the missing song",
    "it didn't have the missing song",
    "neither had the missing song",
    "none had the missing song",
    "the last one didn't have the missing song",
  ],
  [
    SONGS,
    "Didn't have the missing songs",
    "it didn't have the missing songs",
    "neither had the missing songs",
    "none had the missing songs",
    "the last one didn't have the missing songs",
  ],
  ...[
    WRONG_MUSIC,
    "completed download landed no file: each matched no track of its album or lay more than 10 s from every length MusicBrainz lists for its track",
  ].map(
    (reason) =>
      [
        reason,
        "Wasn't the right music",
        "it wasn't the right music",
        "neither was the right music",
        "none was the right music",
        "the last one wasn't the right music",
      ] as const,
  ),
  [
    "another file holds the wanted track's name in its album's folder",
    "Another file has the song's name",
    "another file has the song's name",
    "another file has the song's name",
    "another file has the song's name",
    "another file has the song's name",
  ],
  ...[
    "completed download matched no wanted episode in the library",
    "completed download matched no episode the library wants (series removed, or none monitored or grabbed); release not blocklisted",
  ].map(
    (reason) =>
      [
        reason,
        "Had no episode cider wanted",
        "it had no episode cider wanted",
        "neither had an episode cider wanted",
        "none had an episode cider wanted",
        "the last one had no episode cider wanted",
      ] as const,
  ),
  [
    "completed download holds no audio file in a format cider imports",
    "Had no music files",
    "it had no music files",
    "neither had music files",
    "none had music files",
    "the last one had no music files",
  ],
  [
    "completed download holds no video file cider imports",
    "Had no video file",
    "it had no video file",
    "neither had a video file",
    "none had a video file",
    "the last one had no video file",
  ],
  [
    "completed download's movie file is too small for the movie's runtime",
    "Too small to be the whole movie",
    "it was too small to be the whole movie",
    "neither was big enough to be the whole movie",
    "none was big enough to be the whole movie",
    "the last one was too small to be the whole movie",
  ],
  [
    "completed download's video is only 6 of 107 minutes long",
    "Only 6 of 107 minutes long",
    "it was only 6 of 107 minutes long",
    "neither was the whole length",
    "none was the whole length",
    "the last one was only 6 of 107 minutes long",
  ],
  [
    "completed download's video states no length cider can read, so it replaced no file",
    "Its length couldn't be read",
    "its length couldn't be read",
    "their lengths couldn't be read",
    "their lengths couldn't be read",
    "the last one's length couldn't be read",
  ],
  [
    "the file in the library states no length cider can read, so it was not replaced",
    "Your file's length couldn't be read",
    "your file's length couldn't be read",
    "your file's length couldn't be read",
    "your file's length couldn't be read",
    "your file's length couldn't be read",
  ],
  ...[
    DEAD_POST,
    "download client reported an error: Repair failed, not enough repair blocks (12 short)",
    "download client reported an error: NZBGet reports the job FAILURE/HEALTH",
  ].map(
    (reason) =>
      [
        reason,
        "Parts were gone from Usenet",
        "parts of it were gone from Usenet",
        "parts of each were gone from Usenet",
        "parts of each were gone from Usenet",
        "parts of the last one were gone from Usenet",
      ] as const,
  ),
  ...[
    REFUSED,
    "2 of 12 files did not transfer: 2 rejected by the peer",
    "no file transferred: 3 rejected by the peer, 9 still waiting in the peer's queue",
  ].map(
    (reason) =>
      [
        reason,
        "The other person refused the files",
        "the other person refused the files",
        "the other people refused the files",
        "the other people refused the files",
        "the other person refused the last one",
      ] as const,
  ),
  [
    "no file transferred: 12 still waiting in the peer's queue",
    "The other person never sent the files",
    "the other person never sent the files",
    "the other people never sent the files",
    "the other people never sent the files",
    "the other person never sent the last one",
  ],
  ...[
    BROKE,
    "download client reported an error: no file transferred: 4 aborted",
    "a file in the album batch failed to transfer",
  ].map(
    (reason) =>
      [
        reason,
        "The transfer broke off",
        "the transfer broke off",
        "the transfers broke off",
        "the transfers broke off",
        "the last transfer broke off",
      ] as const,
  ),
  [
    "grab refused twice: the soulseek peer folder drifted since it was matched",
    "The other person's folder had changed",
    "the other person's folder had changed",
    "the other people's folders had changed",
    "the other people's folders had changed",
    "the last folder had changed",
  ],
  [
    "grab refused twice: the soulseek peer did not answer the folder listing",
    "The other person didn't answer",
    "the other person didn't answer",
    "the other people didn't answer",
    "the other people didn't answer",
    "the last person didn't answer",
  ],
  [
    "stalled: no download progress within the stall TTL",
    "Stopped moving",
    "it stopped moving",
    "they stopped moving",
    "they stopped moving",
    "the last one stopped moving",
  ],
  [
    "download vanished from the client before completing",
    "Disappeared from the download client",
    "it disappeared from the download client",
    "they disappeared from the download client",
    "they disappeared from the download client",
    "the last one disappeared from the download client",
  ],
  [
    "completed download's source files were deleted outside cider",
    "Its files were deleted before the import",
    "its files were deleted before the import",
    "their files were deleted before the import",
    "their files were deleted before the import",
    "the last one's files were deleted before the import",
  ],
  [
    "completed download with no library target imported nothing within a day of its grab",
    "Fitted nothing in the library",
    "it fitted nothing in the library",
    "neither fitted anything in the library",
    "none fitted anything in the library",
    "the last one fitted nothing in the library",
  ],
  ...(
    [
      ["its library title was deleted", "Its title was deleted", "the title was deleted"],
      ["the track it was grabbed for was deleted", "Its song was deleted", "the song was deleted"],
      [
        "the request it was grabbed for was taken back",
        "Its request was cancelled",
        "the request was cancelled",
      ],
    ] as const
  ).map(([reason, label, words]) => [reason, label, words, words, words, words] as const),
  [
    "its download was imported for another title",
    "Went to another title",
    "it went to another title",
    "they went to another title",
    "they went to another title",
    "the last one went to another title",
  ],
  ...[
    "download client reported an error: unregistered torrent",
    "download client reported an error: Post-processing was aborted",
    "download client reported an error: Repair failed at https://tracker.example/<redacted>",
  ].map(
    (reason) =>
      [
        reason,
        "The download client gave an error",
        "the download client gave an error",
        "the download client gave an error",
        "the download client gave an error",
        "the download client gave an error",
      ] as const,
  ),
];

describe("failureLabel", () => {
  it.each(REASONS)("says %s in plain words", (reason, label) => {
    expect(failureLabel(reason)).toBe(label);
  });

  it.each(STORED_BY_THE_SERVER)("has words for %s, as the server stores it", (reason) => {
    expect(failureLabel(reason)).not.toBe(upperFirst(reason));
  });

  it.each([
    ["deleted by operator", "Deleted by you"],
    ["grab completed without landing this episode", "Didn't have this episode"],
    ["grab failed before it could be recorded", "cider couldn't record the download"],
    [
      "import conflict: /library/tv/Show/Season 1/Show - S01E01.mkv already exists",
      "Another file has its name",
    ],
    [
      "grab refused twice: torrent fetch returned status 404 Not Found",
      "Refused twice when grabbed",
    ],
    ["grab refused twice: the peer folder holds no audio files to enqueue", "Had no music files"],
    [UNKNOWN, "A reason no writer is known to write"],
  ])("says %s, which ends no download", (reason, label) => {
    expect(failureLabel(reason)).toBe(label);
  });
});

describe("triedSentence", () => {
  const tried = (copies: number, ...reasons: readonly string[]) =>
    triedSentence(
      copies,
      reasons.map((reason) => ({ reason, copies: 1 })),
    );

  it.each(REASONS)("counts the copies that failed for %s", (reason, _label, one, two, three) => {
    expect([tried(1, reason), tried(2, reason), tried(3, reason)]).toEqual([
      `1 copy tried, ${one}`,
      `2 copies tried, ${two}`,
      `3 copies tried, ${three}`,
    ]);
  });

  it.each(REASONS)(
    "lets %s speak for older copies that failed otherwise",
    (reason, _label, _one, _two, _three, last) => {
      const other = reason.startsWith("stalled") ? WRONG_MUSIC : "stalled: no progress";
      expect(tried(4, reason, other)).toBe(`4 copies tried, ${last}`);
    },
  );

  it("takes two wordings of one cause as one", () => {
    expect(tried(12, REFUSED, "2 of 12 files did not transfer: 2 rejected by the peer")).toBe(
      "12 copies tried, the other people refused the files",
    );
  });

  it("speaks of the one song once any copy was tried for it alone", () => {
    expect([tried(2, SONGS, SONG), tried(3, SONG, SONGS), tried(3, SONGS, BROKE, SONG)]).toEqual([
      "2 copies tried, neither had the missing song",
      "3 copies tried, none had the missing song",
      "3 copies tried, the last one didn't have the missing song",
    ]);
  });

  it("ends after the count where the newest copy's grab stored no reason", () => {
    expect([tried(1, ""), tried(3, "", SONGS)]).toEqual(["1 copy tried", "3 copies tried"]);
  });

  it("shows a reason it does not know as stored", () => {
    expect([tried(1, UNKNOWN), tried(2, UNKNOWN, SONG)]).toEqual([
      `1 copy tried: ${UNKNOWN}`,
      `2 copies tried, the last one: ${UNKNOWN}`,
    ]);
  });
});

describe("a text the download client wrote", () => {
  it("never shows where an address was cut", () => {
    const shown = REASONS.flatMap(([reason]) => [
      failureLabel(reason),
      triedSentence(2, [{ reason, copies: 2 }]),
    ]);
    expect(shown.filter((text) => text.includes("<redacted>"))).toEqual([]);
  });
});
