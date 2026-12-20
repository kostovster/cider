import { describe, expect, expectTypeOf, it } from "vitest";

import { EPISODE_PARAM, titlePath } from "@/lib/titlePath";

describe("titlePath", () => {
  it("names each kind's detail page", () => {
    expect(titlePath("movie", 12)).toBe("/admin/movies/12");
    expect(titlePath("series", 7)).toBe("/admin/series/7");
    expect(titlePath("artist", 3)).toBe("/admin/artists/3");
    expect(titlePath("album", 41)).toBe("/admin/albums/41");
  });

  it("opens a series page on an episode", () => {
    expect(titlePath("series", 7, { episode: 88 })).toBe("/admin/series/7?episode=88");
    expect(new URLSearchParams("?episode=88").get(EPISODE_PARAM)).toBe("88");
  });

  it("takes an episode for a series only", () => {
    expectTypeOf<Parameters<typeof titlePath<"movie">>>().toEqualTypeOf<["movie", number]>();
    expectTypeOf<Parameters<typeof titlePath<"series">>>().toEqualTypeOf<
      ["series", number, { readonly episode?: number }?]
    >();
  });
});
