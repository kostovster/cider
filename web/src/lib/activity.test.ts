import { describe, expect, it } from "vitest";

import { dayDetail, dayRoute, daySubject } from "@/lib/activity";
import { makeTitleDay as day } from "@/test/fixtures";

describe("daySubject", () => {
  it("names an album by its artist and title, and a movie by its title", () => {
    expect(daySubject(day({ mediaType: "album", title: "Animals", artist: "Pink Floyd" }))).toBe(
      "Pink Floyd · Animals",
    );
    expect(daySubject(day({ title: "Furiosa" }))).toBe("Furiosa");
  });

  it("names one episode by its code and title, a season by its number, several by their count", () => {
    const series = { mediaType: "series" as const, title: "Severance" };
    expect(daySubject(day({ ...series, seasonNumber: 2, episodeNumber: 3 }))).toBe(
      "Severance S2E3",
    );
    expect(
      daySubject(
        day({ ...series, seasonNumber: 2, episodeNumber: 3, episodeTitle: "Who Is Alive?" }),
      ),
    ).toBe("Severance S2E3 · Who Is Alive?");
    expect(daySubject(day({ ...series, seasonNumber: 2 }))).toBe("Severance season 2");
    expect(daySubject(day({ ...series, seasonNumber: 0 }))).toBe("Severance specials");
    expect(daySubject(day({ ...series, count: 4 }))).toBe("Severance · 4 episodes");
    expect(daySubject(day(series))).toBe("Severance");
  });
});

describe("dayDetail", () => {
  const arrival = (count: number, copies: number) =>
    dayDetail(day({ mediaType: "album", outcome: "imported", count, copies }));

  it("counts an album's tracks and says at which try they came", () => {
    expect([arrival(12, 0), arrival(1, 0), arrival(1, 1), arrival(9, 3)]).toEqual([
      "12 tracks",
      "1 song",
      "1 song · second try",
      "9 tracks · 4 tries",
    ]);
  });

  it("says only the try for a movie and a series, and nothing at the first", () => {
    expect(dayDetail(day({ outcome: "upgraded", copies: 1 }))).toBe("second try");
    expect(dayDetail(day({ mediaType: "series", count: 3 }))).toBeNull();
  });

  it("says how many copies were tried and why none served", () => {
    expect(
      dayDetail(
        day({
          outcome: "looking",
          count: 0,
          copies: 2,
          reasons: [{ reason: "the download holds no copy of the wanted track", copies: 2 }],
        }),
      ),
    ).toBe("2 copies tried, neither had the missing song");
  });
});

describe("dayRoute", () => {
  it("links each library to its page, a series to its one episode", () => {
    expect(dayRoute(day({ titleId: 7 }))).toBe("/admin/movies/7");
    expect(dayRoute(day({ mediaType: "album", titleId: 3 }))).toBe("/admin/albums/3");
    expect(dayRoute(day({ mediaType: "series", titleId: 9 }))).toBe("/admin/series/9");
    expect(dayRoute(day({ mediaType: "series", titleId: 9, episodeId: 42 }))).toBe(
      "/admin/series/9?episode=42",
    );
  });
});
