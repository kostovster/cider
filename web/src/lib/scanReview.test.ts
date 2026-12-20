import { describe, expect, it } from "vitest";

import type { ReviewRefusalView } from "@/lib/api";
import { MEDIA } from "@/lib/libraryMedia";
import {
  candidateKind,
  causeGroups,
  causeLine,
  folderArtist,
  folderName,
  matchPercent,
  mediaIcon,
  refusalSummary,
  searchSeed,
  tagsLine,
  whyLine,
  type UnrecordedCause,
} from "@/lib/scanReview";
import { makeReviewCandidate, makeReviewItem } from "@/test/fixtures";

const CAUSES: readonly UnrecordedCause[] = [
  "no_album",
  "no_track_number",
  "no_slot",
  "title_disagrees",
  "untitled",
  "no_track",
  "held_track",
  "competing_claim",
  "conflict",
  "on_another_album",
  "tagged_for_another_album",
  "non_utf8_path",
];

const TAGS = { album: "Home", artist: "20syl", disc: 2, track: 2, length_ms: null };

describe("a review row's library", () => {
  it("gives each of the three libraries its own icon and candidates", () => {
    expect(
      (["movie", "series", "music"] as const).map((media_type) => {
        const item = makeReviewItem({ media_type });
        return [mediaIcon(item), candidateKind(item)];
      }),
    ).toEqual([
      [MEDIA.movies.icon, "movie"],
      [MEDIA.tv.icon, "series"],
      [MEDIA.music.icon, "album"],
    ]);
  });
});

describe("folderName", () => {
  it("names a row by the last part of its path", () => {
    expect(folderName(makeReviewItem({ path: "/music/Mark Farina/Mushroom Jazz (1996)" }))).toBe(
      "Mushroom Jazz (1996)",
    );
    expect(folderName(makeReviewItem({ path: "/music/Older/" }))).toBe("Older");
  });
});

describe("folderArtist and searchSeed", () => {
  it("read the artist and album the scan parsed", () => {
    const item = makeReviewItem({
      path: "/music/Yael Naïm/Older",
      parsed_guess: { artist: "Yael Naïm", album: "Older" },
    });
    expect(folderArtist(item)).toBe("Yael Naïm");
    expect(searchSeed(item)).toBe("Older");
  });

  it("start a search from the folder name when the scan parsed nothing", () => {
    const item = makeReviewItem({ path: "/movies/Teh Matriks", parsed_guess: null });
    expect(folderArtist(item)).toBeNull();
    expect(searchSeed(item)).toBe("Teh Matriks");
  });
});

describe("matchPercent", () => {
  it("rounds a score to a whole percent", () => {
    expect(matchPercent(0.915)).toBe("92%");
    expect(matchPercent(1)).toBe("100%");
  });
});

describe("whyLine", () => {
  it("says every part matches the folder", () => {
    expect(whyLine({ artist: "matches", title: "matches", year: "matches" })).toBe(
      "Artist, title and year match the folder",
    );
  });

  it("names what matches and what differs", () => {
    expect(whyLine({ artist: "matches", title: "differs", year: "unknown" })).toBe(
      "Artist matches, title differs",
    );
    expect(whyLine({ artist: "matches", title: "differs", year: "differs" })).toBe(
      "Artist matches, title and year differ",
    );
  });

  it("leaves out the artist of a movie and a year the folder lacks", () => {
    expect(whyLine({ artist: null, title: "matches", year: "unknown" })).toBe(
      "Title matches the folder",
    );
    expect(whyLine({ artist: null, title: "differs", year: "unknown" })).toBe(
      "Title differs from the folder",
    );
  });

  it("is absent for a candidate stored without its facts", () => {
    expect(whyLine(null)).toBeNull();
  });
});

describe("tagsLine", () => {
  it("shows an artist tag that differs from the folder's", () => {
    expect(tagsLine(TAGS, "Electro Deluxe")).toBe("Tags: Home · 20syl · disc 2, track 2");
  });

  it("leaves out an artist tag that names the folder's artist, and adds the length", () => {
    expect(
      tagsLine(
        {
          album: "Liquid Spirit",
          artist: "Gregory Porter",
          disc: 1,
          track: 18,
          length_ms: 208_000,
        },
        "Gregory Porter",
      ),
    ).toBe("Tags: Liquid Spirit · disc 1, track 18 · 3:28");
  });

  it("is absent when the file carries no tag", () => {
    expect(tagsLine(null, "Older")).toBeNull();
    expect(
      tagsLine({ album: null, artist: null, disc: null, track: null, length_ms: null }, null),
    ).toBeNull();
  });
});

describe("causeGroups", () => {
  it("groups items by cause in first-seen order and leaves out those with none", () => {
    const files = [
      { name: "01", cause: "b" },
      { name: "02", cause: null },
      { name: "03", cause: "a" },
      { name: "04", cause: "b" },
    ];
    expect(causeGroups(files, (file) => file.cause)).toEqual([
      { cause: "b", items: [files[0], files[3]] },
      { cause: "a", items: [files[2]] },
    ]);
  });
});

describe("refusalSummary", () => {
  const candidates = [
    makeReviewCandidate({ id: "mbid:farina:mj1", title: "Mushroom Jazz" }),
    makeReviewCandidate({ id: "mbid:porter:ls", title: "Liquid Spirit" }),
  ];

  function refusedFiles(...causes: UnrecordedCause[]): ReviewRefusalView["files"] {
    return causes.map((cause, i) => ({ file: `${i + 1}.m4a`, reason: "…", cause }));
  }

  function refusedOn(candidateId: string, files: ReviewRefusalView["files"]): ReviewRefusalView {
    return {
      candidate_id: candidateId,
      message: "…",
      refused_at: 1_763_025_240,
      files,
      retryable: false,
    };
  }

  it("counts the files each cause left out after the album no file fits, as drawn", () => {
    const files = refusedFiles(...Array<UnrecordedCause>(11).fill("title_disagrees"), "no_slot");
    expect(refusalSummary(refusedOn("mbid:farina:mj1", files), candidates)).toBe(
      "No file fits Mushroom Jazz: 11 titles disagree with their track, 1 file has no track at " +
        "its number.",
    );
  });

  it("words a cause that left out one file in the singular", () => {
    const files = refusedFiles("tagged_for_another_album");
    expect(refusalSummary(refusedOn("mbid:porter:ls", files), candidates)).toBe(
      "No file fits Liquid Spirit: 1 file is tagged for another album.",
    );
  });

  it("words every cause the server names, one file and several", () => {
    const phrases = CAUSES.map((cause) => {
      const one = refusalSummary(refusedOn("mbid:farina:mj1", refusedFiles(cause)), candidates);
      const two = refusalSummary(
        refusedOn("mbid:farina:mj1", refusedFiles(cause, cause)),
        candidates,
      );
      return [cause, one.replace("No file fits Mushroom Jazz: ", ""), two.replace(/^.*: /, "")];
    });
    expect(phrases).toEqual([
      [
        "no_album",
        "the album is no longer in the library.",
        "the album is no longer in the library.",
      ],
      ["no_track_number", "1 file has no track number.", "2 files have no track number."],
      ["no_slot", "1 file has no track at its number.", "2 files have no track at their number."],
      [
        "title_disagrees",
        "1 title disagrees with its track.",
        "2 titles disagree with their track.",
      ],
      ["untitled", "1 file has no title tag.", "2 files have no title tag."],
      ["no_track", "1 file matches no track.", "2 files match no track."],
      [
        "held_track",
        "1 file duplicates a track already held.",
        "2 files duplicate tracks already held.",
      ],
      [
        "competing_claim",
        "1 file claims a track another file claims.",
        "2 files claim tracks other files claim.",
      ],
      ["conflict", "1 file's place is taken.", "2 files' places are taken."],
      ["on_another_album", "1 file is on another album.", "2 files are on another album."],
      [
        "tagged_for_another_album",
        "1 file is tagged for another album.",
        "2 files are tagged for another album.",
      ],
      [
        "non_utf8_path",
        "1 file has a path that is not UTF-8.",
        "2 files have paths that are not UTF-8.",
      ],
    ]);
  });

  it("names the chosen album when a search replaced the refused candidate", () => {
    const files = refusedFiles("on_another_album");
    expect(refusalSummary(refusedOn("mbid:gone:rg", files), candidates)).toBe(
      "No file fits the chosen album: 1 file is on another album.",
    );
  });

  it("reads a refusal naming no file as the server answered it", () => {
    const refusal = {
      candidate_id: "tmdb:603",
      message: "the metadata provider did not answer",
      refused_at: 1_763_025_240,
      files: [],
      retryable: true,
    };
    expect(refusalSummary(refusal, candidates)).toBe("The metadata provider did not answer");
  });
});

describe("causeLine", () => {
  it("states each cause in short, the drawn two as drawn", () => {
    expect(CAUSES.map((cause) => [cause, causeLine(cause)])).toEqual([
      ["no_album", "The album is no longer in the library"],
      ["no_track_number", "No track number in its tags or name"],
      ["no_slot", "The album has no track at this disc and number"],
      ["title_disagrees", "The title disagrees with the track at this disc and number"],
      ["untitled", "The file has no title tag to compare with the track"],
      ["no_track", "It matches no track of the album"],
      ["held_track", "Its track already holds a file"],
      ["competing_claim", "Another file of the folder claims its track"],
      ["conflict", "Another file holds its destination"],
      ["on_another_album", "Another album records it"],
      ["tagged_for_another_album", "Its tags name another album"],
      ["non_utf8_path", "Its path is not UTF-8"],
    ]);
  });
});
