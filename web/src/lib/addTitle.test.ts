import { describe, expect, it } from "vitest";

import { bestNamedFirst, libraryPath, musicGroups, pickKey, pickKind } from "@/lib/addTitle";
import type { AddPick } from "@/store/add-title";

const ALBUM = {
  mb_id: "rg",
  artist_mb_id: "a",
  artist_name: "Daft Punk",
  artist_id: null,
  cover_art_url: "",
  release_type: "Album",
  library: null,
};
const movie = (title: string): AddPick => ({
  kind: "movie",
  candidate: { title, tmdb_id: 1, library: null },
});
const artist = (name: string): AddPick => ({
  kind: "artist",
  candidate: { name, mb_id: "a", library: null },
});
const album = (title: string): AddPick => ({ kind: "artist", candidate: { ...ALBUM, title } });

describe("a pick", () => {
  it("tells an album from an artist", () => {
    expect([artist("Air"), album("Air"), movie("Air")].map(pickKind)).toEqual([
      "artist",
      "album",
      "movie",
    ]);
    expect([artist("Air"), album("Air"), movie("Air")].map(pickKey)).toEqual([
      "artist:a",
      "album:rg",
      "movie:1",
    ]);
  });

  it("names a series with no TMDB id by its title", () => {
    const pick: AddPick = {
      kind: "series",
      candidate: { title: "Idless Show", tmdb_id: null, library: null },
    };
    expect(pickKey(pick)).toBe("series:Idless Show");
  });

  it("stands for the library's own title once cider has it", () => {
    expect(libraryPath(album("Discovery"))).toBeNull();
    expect(
      libraryPath({
        kind: "artist",
        candidate: { ...ALBUM, title: "Discovery", library: { id: 31, held: false } },
      }),
    ).toBe("/admin/albums/31");
  });
});

describe("bestNamedFirst", () => {
  it("puts an exact name first, then those starting so, the rest as they came", () => {
    const picks = ["My Silo Project", "Silo City", "Silo"].map(movie);
    expect(bestNamedFirst("silo", picks)).toEqual([picks[2], picks[1], picks[0]]);
  });

  it("finds a series by its original title", () => {
    const greek: AddPick = {
      kind: "series",
      candidate: {
        title: "Great Greek Myths",
        original_title: "Les grands mythes",
        tmdb_id: 2,
        library: null,
      },
    };
    const other = movie("Mythes");
    expect(bestNamedFirst("les grands mythes", [other, greek])).toEqual([greek, other]);
  });
});

describe("musicGroups", () => {
  it.each([
    ["the album named with its artist", "daft punk discovery", ["album", "artist"]],
    ["the artists on a tie", "discovery", ["artist", "album"]],
  ])("leads with %s", (_case, typed, order) => {
    const groups = musicGroups(typed, {
      artists: [artist("Discovery")],
      albums: [album("Homework"), album("Discovery")],
    });
    expect(groups.map(({ kind }) => kind)).toEqual(order);
  });

  it("shows three artists and five albums unasked", () => {
    const groups = musicGroups("x", { artists: [], albums: [] });
    expect(groups.map(({ kind, shown }) => [kind, shown])).toEqual([
      ["artist", 3],
      ["album", 5],
    ]);
  });
});
