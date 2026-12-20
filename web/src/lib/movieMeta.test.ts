import { describe, expect, it } from "vitest";

import type { MovieView } from "@/lib/api";
import {
  QUALITY_TIERS,
  profileWantsLabel,
  profileWantsValue,
  qualityTierLabel,
  releaseDayLine,
  releaseLine,
  releaseTierLabel,
  runtimeLabel,
  searchStartPhrase,
  searchStartsNote,
  waitingSentence,
} from "@/lib/movieMeta";

const NOW_MS = Date.parse("2026-11-16T12:00:00");
const DEC_3 = "2026-12-03T12:00:00";

function gate(
  release: NonNullable<MovieView["release_gate"]>["release"],
  opensAt: string | null,
): NonNullable<MovieView["release_gate"]> {
  return { release, opens_at: opensAt };
}

describe("a held movie's release", () => {
  it("names the release it waits for, and its day", () => {
    expect(releaseLine(gate("digital", DEC_3))).toBe("Digital release");
    expect(releaseLine(gate("cinema", DEC_3))).toBe("In cinemas");
    expect(releaseLine(gate("digital_and_physical", DEC_3))).toBe("Digital and physical release");
    expect(releaseDayLine(gate("cinema", DEC_3), NOW_MS)).toBe("In cinemas 3 Dec");
    expect(releaseDayLine(gate("digital", DEC_3), NOW_MS)).toBe("Digital release 3 Dec");
    expect(releaseDayLine(gate("digital", "2027-01-06T12:00:00"), NOW_MS)).toBe(
      "Digital release 6 Jan",
    );
    expect(waitingSentence(gate("digital", DEC_3), NOW_MS)).toBe(
      "Waiting for the digital release on 3 Dec",
    );
  });

  it("says when an added movie's search starts", () => {
    expect([
      searchStartPhrase({ release_gate: null }, NOW_MS),
      searchStartPhrase({ release_gate: gate("cinema", DEC_3) }, NOW_MS),
      searchStartPhrase({ release_gate: gate(null, null) }, NOW_MS),
    ]).toEqual(["searching now", "searching from 3 Dec", "searching once a release date is known"]);
  });

  it("says an undated gate has no release date, and no day", () => {
    expect(releaseLine(gate(null, null))).toBe("No release date");
    expect(releaseDayLine(gate(null, null), NOW_MS)).toBe("No release date yet");
    expect(waitingSentence(gate(null, null), NOW_MS)).toBe("Waiting for a release date");
  });

  it("says when searching starts and how often it then runs", () => {
    const monitored = { monitored: true, cadenceSecs: 4 * 3600 };
    expect(searchStartsNote(gate("digital", DEC_3), monitored, NOW_MS)).toBe(
      "Searching starts on 3 Dec, then every 4 hours.",
    );
    expect(
      searchStartsNote(gate("digital", DEC_3), { monitored: true, cadenceSecs: undefined }, NOW_MS),
    ).toBe("Searching starts on 3 Dec.");
    expect(searchStartsNote(gate(null, null), monitored, NOW_MS)).toBe(
      "Searching starts once its release date is known.",
    );
  });

  it("promises no search for an unmonitored movie", () => {
    const unmonitored = { monitored: false, cadenceSecs: 4 * 3600 };
    expect(searchStartsNote(gate("digital", DEC_3), unmonitored, NOW_MS)).toBe(
      "Out on 3 Dec. Cider won't search for it while it is not monitored.",
    );
    expect(searchStartsNote(gate(null, null), unmonitored, NOW_MS)).toBe(
      "No release date yet. Cider won't search for it while it is not monitored.",
    );
  });
});

describe("the search cadence in the note", () => {
  it("counts hours, one hour, and minutes", () => {
    const note = (cadenceSecs: number) =>
      searchStartsNote(gate("digital", DEC_3), { monitored: true, cadenceSecs }, NOW_MS);
    expect([note(4 * 3600), note(3600), note(1800)]).toEqual([
      "Searching starts on 3 Dec, then every 4 hours.",
      "Searching starts on 3 Dec, then every hour.",
      "Searching starts on 3 Dec, then every 30 minutes.",
    ]);
  });
});

describe("runtimeLabel", () => {
  it("reads hours and minutes", () => {
    expect([runtimeLabel(117), runtimeLabel(48), runtimeLabel(120)]).toEqual([
      "1 h 57 min",
      "48 min",
      "2 h",
    ]);
  });
});

describe("profileWantsValue", () => {
  it("names the cutoff and the language", () => {
    expect(profileWantsValue({ cutoff: "WebDl1080p", language: "en" })).toBe(
      "WEB-DL 1080p · English",
    );
    expect(profileWantsValue({ cutoff: "BluRay2160p", language: "any" })).toBe(
      "Blu-ray 2160p · any language",
    );
  });
});

describe("QUALITY_TIERS", () => {
  it("places each resolution-only rung directly below its resolution's WEB-DL rung", () => {
    // The ladder mirrors cider-core's `QualityTier` order: each
    // `UnknownSource<res>` sits immediately before that resolution's WEB-DL rung.
    for (const [unknown, webdl] of [
      ["UnknownSource720p", "WebDl720p"],
      ["UnknownSource1080p", "WebDl1080p"],
      ["UnknownSource2160p", "WebDl2160p"],
    ] as const) {
      expect(QUALITY_TIERS.indexOf(unknown) + 1).toBe(QUALITY_TIERS.indexOf(webdl));
    }
  });

  it("labels the resolution-only rungs without implying a source", () => {
    expect(qualityTierLabel("UnknownSource720p")).toBe("720p (unknown source)");
    expect(qualityTierLabel("UnknownSource1080p")).toBe("1080p (unknown source)");
    expect(qualityTierLabel("UnknownSource2160p")).toBe("2160p (unknown source)");
  });
});

describe("releaseTierLabel", () => {
  it("labels a video and an audio tier from the one wire enum", () => {
    expect(releaseTierLabel("WebDl1080p")).toBe("WEB-DL 1080p");
    expect(releaseTierLabel("Flac")).toBe("FLAC");
  });
});

describe("profileWantsLabel", () => {
  it("names the cutoff and the language", () => {
    expect(profileWantsLabel({ cutoff: "WebDl1080p", language: "en" })).toBe(
      "Wants WEB-DL 1080p in English",
    );
  });

  it("leaves the language out for a profile that admits any", () => {
    expect(profileWantsLabel({ cutoff: "BluRay2160p", language: "any" })).toBe(
      "Wants Blu-ray 2160p",
    );
  });
});
