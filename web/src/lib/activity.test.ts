import { describe, expect, it } from "vitest";

import { activityDetail, activityRoute, activitySubject } from "@/lib/activity";
import { makeActivityEntry as entry } from "@/test/fixtures";

describe("activitySubject", () => {
  it("names an album by its artist and title", () => {
    expect(
      activitySubject(entry({ mediaType: "album", title: "Animals", artist: "Pink Floyd" })),
    ).toBe("Pink Floyd · Animals");
  });

  it("names one episode by its code and title, a season by number, and several by count", () => {
    const series = { mediaType: "series" as const, title: "Severance" };
    expect(activitySubject(entry({ ...series, seasonNumber: 2, episodeNumber: 3 }))).toBe(
      "Severance S2E3",
    );
    expect(
      activitySubject(
        entry({ ...series, seasonNumber: 2, episodeNumber: 3, episodeTitle: "Who Is Alive?" }),
      ),
    ).toBe("Severance S2E3 · Who Is Alive?");
    expect(
      activitySubject(entry({ ...series, seasonNumber: 2, episodeNumber: 3, episodeTitle: "" })),
    ).toBe("Severance S2E3");
    expect(activitySubject(entry({ ...series, seasonNumber: 2 }))).toBe("Severance season 2");
    expect(activitySubject(entry({ ...series, count: 4 }))).toBe("Severance · 4 episodes");
  });

  it("names season 0 the specials", () => {
    expect(
      activitySubject(entry({ mediaType: "series", title: "Severance", seasonNumber: 0 })),
    ).toBe("Severance specials");
  });

  it("names a movie by its title", () => {
    expect(activitySubject(entry({ title: "Furiosa" }))).toBe("Furiosa");
  });
});

describe("activityDetail", () => {
  it("gives a failure's reason first", () => {
    expect(activityDetail(entry({ kind: "failed", reason: "Stalled", release: "R" }))).toBe(
      "Stalled",
    );
  });

  it("counts an album's tracks, else names a release that differs from the title", () => {
    expect(activityDetail(entry({ mediaType: "album", count: 12, release: "x" }))).toBe(
      "12 tracks",
    );
    expect(activityDetail(entry({ kind: "failed", release: "Furiosa.2024.1080p" }))).toBe(
      "Furiosa.2024.1080p",
    );
    expect(activityDetail(entry({ title: "Furiosa", release: "Furiosa" }))).toBeNull();
    expect(activityDetail(entry())).toBeNull();
  });
});

describe("activityRoute", () => {
  it("links each library to its detail page", () => {
    expect(activityRoute(entry({ titleId: 7 }))).toBe("/admin/movies/7");
    expect(activityRoute(entry({ mediaType: "album", titleId: 3 }))).toBe("/admin/albums/3");
    expect(activityRoute(entry({ mediaType: "series", titleId: 9 }))).toBe("/admin/series/9");
    expect(activityRoute(entry({ mediaType: "series", titleId: 9, episodeId: 42 }))).toBe(
      "/admin/series/9?episode=42",
    );
  });

  it("has no link without a library title", () => {
    expect(activityRoute(entry({ mediaType: null, titleId: null }))).toBeNull();
  });
});
