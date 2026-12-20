import { describe, expect, it } from "vitest";

import { LIBRARY_MEDIA, libraryMediaOf } from "@/lib/libraryMedia";

describe("libraryMediaOf", () => {
  it("names each library by its own string and nothing for any other", () => {
    expect([...LIBRARY_MEDIA, "books", "Movies", ""].map(libraryMediaOf)).toEqual([
      "movies",
      "tv",
      "music",
      null,
      null,
      null,
    ]);
  });
});
