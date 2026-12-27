import { describe, expect, it } from "vitest";

import type { AlbumView } from "@/lib/api";
import { makeAlbum } from "@/test/fixtures";
import { shelvesOf } from "@/routes/admin/artist/shelves";

const HELD = { track_count: 12, have_track_count: 12, state: "available" } as const;
const ELSEWHERE = { monitored: false, state: "upcoming" } as const;

function album(title: string, overrides: Partial<AlbumView>): AlbumView {
  return makeAlbum({ title, ...overrides });
}

function released(year: number | null): Pick<AlbumView, "released_at"> {
  return { released_at: year === null ? null : `${year}-01-01T00:00:00Z` };
}

const titles = (albums: readonly AlbumView[]) => albums.map(({ title }) => title);

describe("shelvesOf", () => {
  it("puts every album on exactly one shelf", () => {
    const shelves = shelvesOf([
      album("whole", { ...HELD, monitored: false }),
      album("in part", { ...HELD, have_track_count: 3, state: "missing" }),
      album("more of it coming", { ...HELD, have_track_count: 3, state: "downloading" }),
      album("missing", { track_count: 12, state: "missing" }),
      album("ahead", { state: "upcoming" }),
      album("fetched once", { state: "downloading", monitored: false }),
      album("listed", ELSEWHERE),
      album("listed, once wanted", { track_count: 12, state: "missing", monitored: false }),
    ]);

    expect({
      library: titles(shelves.library),
      wanted: titles(shelves.wanted),
      rest: shelves.rest.map(({ type, albums }) => [type, titles(albums)]),
    }).toEqual({
      library: ["in part", "more of it coming", "whole"],
      wanted: ["ahead", "fetched once", "missing"],
      rest: [["Album", ["listed", "listed, once wanted"]]],
    });
  });

  it("orders each shelf newest first, undated last", () => {
    const shelf = (overrides: Partial<AlbumView>) => [
      album("undated", { ...overrides, ...released(null) }),
      album("old", { ...overrides, ...released(2003) }),
      album("new, B", { ...overrides, ...released(2026) }),
      album("new, A", { ...overrides, ...released(2026) }),
    ];
    const { library, wanted, rest } = shelvesOf([
      ...shelf(HELD),
      ...shelf({ state: "missing" }),
      ...shelf(ELSEWHERE),
    ]);

    const newestFirst = ["new, A", "new, B", "old", "undated"];
    expect([titles(library), titles(wanted), titles(rest[0]?.albums ?? [])]).toEqual([
      newestFirst,
      newestFirst,
      newestFirst,
    ]);
  });

  it("orders the albums of one year by the day they came out, then by title", () => {
    const on = (title: string, day: string) =>
      album(title, { ...HELD, released_at: `${day}T00:00:00Z` });

    const { library } = shelvesOf([
      on("in March", "2026-03-20"),
      on("the same day, B", "2026-11-06"),
      on("the year before", "2025-12-31"),
      on("the same day, A", "2026-11-06"),
    ]);

    expect(titles(library)).toEqual([
      "the same day, A",
      "the same day, B",
      "in March",
      "the year before",
    ]);
  });

  it("groups the rest by release type in the drawn order, a type it does not know last", () => {
    const types = ["Audiobook", "Other", "Single", "Album", "Ep", "Single"];
    const { rest } = shelvesOf(
      types.map((release_type, id) => makeAlbum({ ...ELSEWHERE, id, release_type })),
    );

    expect(rest.map(({ type, albums }) => [type, albums.length])).toEqual([
      ["Album", 1],
      ["Ep", 1],
      ["Single", 2],
      ["Other", 1],
      ["Audiobook", 1],
    ]);
  });
});
