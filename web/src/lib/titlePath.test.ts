import { describe, expect, expectTypeOf, it } from "vitest";

import {
  EPISODE_PARAM,
  LENS_PARAM,
  listPath,
  portalTitlePath,
  titlePath,
  titlesRoot,
  type MovieLens,
  type MusicLens,
  type SeriesLens,
} from "@/lib/titlePath";

describe("titlesRoot", () => {
  it("names what each kind's pages lie under", () => {
    expect(titlesRoot("movie")).toBe("/admin/movies");
    expect(titlesRoot("series")).toBe("/admin/series");
    expect(titlesRoot("artist")).toBe("/admin/artists");
    expect(titlesRoot("album")).toBe("/admin/albums");
  });
});

describe("listPath", () => {
  it("names each library's list", () => {
    expect(listPath("movie")).toBe("/admin/movies");
    expect(listPath("series")).toBe("/admin/series");
    expect(listPath("artist")).toBe("/admin/artists");
  });

  it("opens a list on a lens", () => {
    expect(listPath("movie", "missing")).toBe("/admin/movies?lens=missing");
    expect(listPath("series", "on-disk")).toBe("/admin/series?lens=on-disk");
    expect(new URLSearchParams("?lens=missing").get(LENS_PARAM)).toBe("missing");
  });

  it("takes only a lens its list has", () => {
    expectTypeOf<Parameters<typeof listPath<"movie">>>().toEqualTypeOf<["movie", MovieLens?]>();
    expectTypeOf<Parameters<typeof listPath<"series">>>().toEqualTypeOf<["series", SeriesLens?]>();
    expectTypeOf<Parameters<typeof listPath<"artist">>>().toEqualTypeOf<["artist", MusicLens?]>();
  });
});

describe("portalTitlePath", () => {
  it("names a title's page on the portal", () => {
    expect(portalTitlePath("movie", 693134)).toBe("/request/browse/movies/693134");
    expect(portalTitlePath("series", 204)).toBe("/request/browse/series/204");
  });
});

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
