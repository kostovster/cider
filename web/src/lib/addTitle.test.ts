import { describe, expect, it } from "vitest";

import {
  addQuestions,
  bestNamedFirst,
  libraryPath,
  musicGroups,
  obstacleTo,
  pickKey,
  pickKind,
  type AddLists,
} from "@/lib/addTitle";
import type { AddPick } from "@/store/add-title";
import { ALBUMS_ONLY, MOVIES_FOLDER, SEVERANCE } from "@/test/add-title";
import { METADATA_PROFILE, QUALITY_PROFILE } from "@/test/fixtures";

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

describe("addQuestions", () => {
  const one: AddLists = {
    rootFolders: [MOVIES_FOLDER],
    profiles: [QUALITY_PROFILE],
    metadataProfiles: [ALBUMS_ONLY],
  };
  const more: AddLists = {
    rootFolders: [MOVIES_FOLDER, { ...MOVIES_FOLDER, id: 8 }],
    profiles: [QUALITY_PROFILE, { ...QUALITY_PROFILE, id: 9 }],
    metadataProfiles: [METADATA_PROFILE, ALBUMS_ONLY],
  };
  const none: AddLists = { rootFolders: [], profiles: [], metadataProfiles: [] };
  const series: AddPick = { kind: "series", candidate: SEVERANCE };
  const heldArtists: AddPick = {
    kind: "artist",
    candidate: { ...ALBUM, title: "Discovery", artist_id: 77 },
  };

  it.each<[string, AddPick, AddLists, ReturnType<typeof addQuestions>]>([
    ["a movie, one of each", movie("Silo"), one, []],
    ["a movie, two of each", movie("Silo"), more, ["rootFolder", "qualityProfile"]],
    [
      "a movie, two folders",
      movie("Silo"),
      { ...one, rootFolders: more.rootFolders },
      ["rootFolder"],
    ],
    [
      "a movie, two profiles",
      movie("Silo"),
      { ...one, profiles: more.profiles },
      ["qualityProfile"],
    ],
    ["a movie, none of either", movie("Silo"), none, ["rootFolder", "qualityProfile"]],
    [
      "a movie, a folder that is gone",
      movie("Silo"),
      { ...one, rootFolders: [{ ...MOVIES_FOLDER, state: "missing" }] },
      ["rootFolder"],
    ],
    ["a series, one of each", series, one, ["seasons"]],
    ["a series, two of each", series, more, ["rootFolder", "qualityProfile", "seasons"]],
    ["an artist, one of each", artist("Air"), one, []],
    [
      "an artist, two album types",
      artist("Air"),
      { ...one, metadataProfiles: more.metadataProfiles },
      ["albumTypes"],
    ],
    [
      "an album of a new artist, two album types",
      album("Air"),
      { ...one, metadataProfiles: more.metadataProfiles },
      [],
    ],
    [
      "an album of a new artist, no default album types",
      album("Air"),
      { ...one, metadataProfiles: [METADATA_PROFILE, { ...METADATA_PROFILE, id: 5 }] },
      ["albumTypes"],
    ],
    ["an album of a new artist, two of each", album("Air"), more, ["rootFolder", "qualityProfile"]],
    ["an album of an artist the library holds", heldArtists, more, []],
    ["an album of such an artist, none of anything", heldArtists, none, []],
  ])("%s", (_case, pick, lists, questions) => {
    expect(addQuestions(pick, lists)).toEqual(questions);
  });
});

describe("obstacleTo", () => {
  it.each<[string, AddPick, ReturnType<typeof obstacleTo>]>([
    ["a movie", movie("Silo"), null],
    ["a series", { kind: "series", candidate: SEVERANCE }, null],
    [
      "a series without a TMDB id",
      { kind: "series", candidate: { ...SEVERANCE, tmdb_id: null } },
      "no_tmdb_id",
    ],
    ["an album", album("Air"), null],
    [
      "an album without an artist",
      { kind: "artist", candidate: { ...ALBUM, title: "Air", artist_mb_id: null } },
      "no_artist",
    ],
  ])("%s", (_case, pick, obstacle) => {
    expect(obstacleTo(pick)).toBe(obstacle);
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
