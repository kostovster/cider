import { describe, expect, it } from "vitest";

import { episodeReleasesSubject, movieReleasesSubject } from "@/lib/releaseHeading";

describe("movieReleasesSubject", () => {
  it("names a movie by its title and year", () => {
    expect(movieReleasesSubject({ title: "Wildwood", year: 2025 })).toBe("Wildwood · 2025");
  });

  it("leaves out a year it does not know", () => {
    expect(movieReleasesSubject({ title: "Wildwood", year: null })).toBe("Wildwood");
  });
});

describe("episodeReleasesSubject", () => {
  it("names an episode by its series, its code and its title", () => {
    expect(
      episodeReleasesSubject({
        series: { title: "South Park" },
        seasonNumber: 29,
        episode: { number: 5, title: "We Be Clubbin’" },
      }),
    ).toBe("South Park · S29E5 · We Be Clubbin’");
  });

  it.each([null, ""])("names an untitled episode by its code alone (title %j)", (title) => {
    expect(
      episodeReleasesSubject({
        series: { title: "South Park" },
        seasonNumber: 29,
        episode: { number: 5, title },
      }),
    ).toBe("South Park · S29E5");
  });
});
