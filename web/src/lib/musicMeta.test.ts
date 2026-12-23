import { describe, expect, it } from "vitest";

import type { SearchResultView } from "@/lib/api";
import {
  albumAddedNotice,
  albumCountLabel,
  isMultiDisc,
  releaseYear,
  refusedSearchSentence,
  searchResultSentence,
  searchResultWord,
  trackCountLabel,
  trackNumber,
} from "@/lib/musicMeta";
import { makeTrackView } from "@/test/fixtures";

describe("searchResultWord", () => {
  // `satisfies` makes a result the server adds without a row here fail to compile.
  const WORDS = {
    grabbed: [{ reason: "grabbed", candidates: 3, release_title: "R" }, "Grabbed"],
    no_results: [{ reason: "no_results" }, "Nothing found"],
    all_identity_rejected: [
      { reason: "all_identity_rejected", candidates: 2, sample_titles: [] },
      "Every release rejected",
    ],
    unconfirmed: [{ reason: "unconfirmed", candidates: 1 }, "No release confirmed"],
    all_refused: [{ reason: "all_refused", candidates: 1 }, "Every release refused"],
    all_blocklisted: [{ reason: "all_blocklisted", candidates: 4 }, "All releases blocklisted"],
    all_judged: [{ reason: "all_judged", candidates: 1 }, "Every release tried"],
    no_capable_client: [{ reason: "no_capable_client", candidates: 1 }, "No client can take it"],
    availability_blocked: [{ reason: "availability_blocked" }, "Not out yet"],
    sources_unavailable: [
      { reason: "sources_unavailable", sources: ["The Pirate Bay"] },
      "No source available",
    ],
    search_error: [{ reason: "search_error" }, "Search failed"],
    grab_error: [{ reason: "grab_error", candidates: 1, release_title: "R" }, "Grab failed"],
    unwanted_mid_search: [
      { reason: "unwanted_mid_search", candidates: 1, release_title: "R" },
      "No longer wanted",
    ],
    unreached: [{ reason: "unreached" }, "Not reached"],
  } as const satisfies Record<SearchResultView["reason"], readonly [SearchResultView, string]>;

  it.each(Object.entries(WORDS))("words %s", (_, [result, word]) => {
    expect(searchResultWord(result.reason)).toBe(word);
  });
});

describe("searchResultSentence", () => {
  it("names the sources a search that found nothing missed", () => {
    expect([
      searchResultSentence({ reason: "no_results", missed_sources: ["The Pirate Bay"] }),
      searchResultSentence({
        reason: "all_refused",
        candidates: 2,
        missed_sources: ["The Pirate Bay", "slskd"],
      }),
      searchResultSentence({ reason: "no_results" }),
    ]).toEqual([
      "Nothing found; The Pirate Bay sat out this search",
      "Every release refused; The Pirate Bay and slskd sat out this search",
      "Nothing found",
    ]);
  });
});

describe("refusedSearchSentence", () => {
  it.each([
    [{ reason: "all_refused", candidates: 429 }, "429 releases, none accepted"],
    [
      { reason: "all_identity_rejected", candidates: 12, sample_titles: [] },
      "12 releases, none was this album",
    ],
    [{ reason: "unconfirmed", candidates: 3 }, "3 releases, none could be confirmed"],
    [{ reason: "all_blocklisted", candidates: 13 }, "13 releases, all blocklisted"],
    [{ reason: "all_judged", candidates: 5 }, "5 releases, all tried"],
    [{ reason: "all_refused", candidates: 1 }, "1 release, not accepted"],
    [
      { reason: "all_identity_rejected", candidates: 1, sample_titles: [] },
      "1 release, not this album",
    ],
    [{ reason: "unconfirmed", candidates: 1 }, "1 release, not confirmed"],
    [{ reason: "all_blocklisted", candidates: 1 }, "1 release, blocklisted"],
    [{ reason: "all_judged", candidates: 1 }, "1 release, tried"],
    [
      { reason: "all_refused", candidates: 1_234, missed_sources: ["The Pirate Bay"] },
      "1,234 releases, none accepted; The Pirate Bay sat out this search",
    ],
    [{ reason: "no_results" }, null],
    [{ reason: "grabbed", candidates: 3, release_title: "R" }, null],
    [{ reason: "no_capable_client", candidates: 2 }, null],
  ] as const satisfies readonly (readonly [SearchResultView, string | null])[])(
    "says how %j ended",
    (result, sentence) => {
      expect(refusedSearchSentence(result)).toBe(sentence);
    },
  );
});

describe("releaseYear", () => {
  it("reads the year of a served date, in UTC", () => {
    expect(releaseYear("1973-01-01T00:00:00Z")).toBe(1973);
  });

  it("is null for no date or an unreadable one", () => {
    expect(releaseYear(null)).toBeNull();
    expect(releaseYear(undefined)).toBeNull();
    expect(releaseYear("someday")).toBeNull();
  });
});

describe("albumAddedNotice", () => {
  const nowMs = Date.parse("2026-12-22T18:00:00Z");
  const notice = (released_at: string | null) =>
    albumAddedNotice({ title: "Arecibo", released_at }, nowMs);

  it("names the day an album dated ahead is searched from, in UTC", () => {
    expect(notice("2027-01-01T00:00:00Z")).toBe("Added “Arecibo”, searching from 1 Jan 2027");
  });

  it("says an album out by now, or of no known date, is searched now", () => {
    const now = "Added “Arecibo”, searching now";
    expect([notice("2026-01-01T00:00:00Z"), notice("2026-12-22T18:00:00Z"), notice(null)]).toEqual([
      now,
      now,
      now,
    ]);
  });
});

describe("count labels", () => {
  it("say one and many, thousands separated", () => {
    expect(albumCountLabel(1)).toBe("1 album");
    expect(albumCountLabel(2539)).toBe("2,539 albums");
    expect(trackCountLabel(1)).toBe("1 track");
    expect(trackCountLabel(12)).toBe("12 tracks");
  });
});

describe("track numbers", () => {
  const onDiscs = (...discs: number[]) =>
    discs.map((disc, i) => makeTrackView({ id: i, disc_number: disc, number: i + 1 }));

  it("call an album multi-disc only when its tracks carry more than one disc number", () => {
    expect(isMultiDisc(onDiscs(1, 1))).toBe(false);
    expect(isMultiDisc(onDiscs(2, 2))).toBe(false);
    expect(isMultiDisc(onDiscs(0, 1))).toBe(true);
    expect(isMultiDisc(onDiscs(1, 2))).toBe(true);
    expect(isMultiDisc([])).toBe(false);
  });

  it("lead a track's number with its disc on a multi-disc album", () => {
    const track = makeTrackView({ disc_number: 2, number: 1 });
    expect(trackNumber(track, true)).toBe("2-1");
    expect(trackNumber(track, false)).toBe("1");
  });
});
