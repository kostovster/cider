import { describe, expect, it } from "vitest";

import { leadingGroup } from "@/components/blocks/command-palette/lead";

const exact = { match: "exact", held: true } as const;
const listed = { match: "exact", held: false } as const;
const starts = { match: "starts", held: true } as const;
const words = { match: "words", held: true } as const;
const MOVIES = { label: "Movies" };
const TMDB_KEY = { label: "TMDB API key" };

describe("leadingGroup", () => {
  it.each([
    ["nothing typed", "", undefined, MOVIES, undefined, "actions"],
    ["nothing at all", "gladiator", undefined, undefined, undefined, "provider"],
    ["a title alone", "tulsa", starts, undefined, undefined, "library"],
    ["a title with the word inside alone", "odyssey", words, undefined, undefined, "library"],
    ["a page's whole name, no title", "movies", undefined, MOVIES, undefined, "actions"],
    ["a page's whole name, the word inside a title", "movies", words, MOVIES, undefined, "actions"],
    ["a page's whole name, a title starting so", "movies", starts, MOVIES, undefined, "actions"],
    ["a page's whole name, a title only listed", "movies", listed, MOVIES, undefined, "actions"],
    ["a page's whole name, a held title", "movies", exact, MOVIES, undefined, "library"],
    ["the start of a page's name, no title", "mov", undefined, MOVIES, undefined, "actions"],
    [
      "the start of a page's name, a title starting so",
      "mov",
      starts,
      MOVIES,
      undefined,
      "library",
    ],
    ["the start of a page's name, the word inside", "mov", words, MOVIES, undefined, "actions"],
    [
      "a word inside a command's name",
      "theme",
      undefined,
      { label: "Toggle theme" },
      undefined,
      "provider",
    ],
    ["a setting", "tmdb", undefined, undefined, TMDB_KEY, "settings"],
    [
      "a command and a setting starting so",
      "tmdb",
      undefined,
      { label: "TMDB" },
      TMDB_KEY,
      "actions",
    ],
    ["a setting's whole name", "tmdb api key", undefined, { label: "TMDB" }, TMDB_KEY, "settings"],
  ] as const)("%s", (_case, typed, library, actions, settings, group) => {
    expect(leadingGroup(typed, { library, actions, settings })).toBe(group);
  });
});
