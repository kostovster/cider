import { describe, expect, expectTypeOf, it } from "vitest";

import {
  fillPath,
  type Answer,
  type Method,
  type OptionsArgument,
  type PathOf,
} from "@/lib/apiCall";
import type { MovieView } from "@/lib/api";

describe("fillPath", () => {
  it("puts each parameter in its place", () => {
    expect(
      fillPath("/api/series/{id}/episodes/{episode_id}/files", { id: 7, episode_id: 11 }),
    ).toBe("/api/series/7/episodes/11/files");
  });

  it("encodes what would change the address", () => {
    expect(fillPath("/api/queue/{id}/pause", { id: "a/b ?#%" })).toBe(
      "/api/queue/a%2Fb%20%3F%23%25/pause",
    );
  });

  it("leaves an address without parameters as it is", () => {
    expect(fillPath("/api/movies")).toBe("/api/movies");
  });
});

// The compiler checks these; nothing in them can fail at run time.
describe("what a request takes and answers", () => {
  it("names only an address the server answers under that method", () => {
    expectTypeOf<"/api/movies/{id}">().toExtend<PathOf<"get">>();
    expectTypeOf<"/api/movies/{id}">().not.toExtend<PathOf<"put">>();
    expectTypeOf<"/api/moviez">().not.toExtend<PathOf<"get">>();
  });

  it("answers the served view, or nothing where no body is sent", () => {
    expectTypeOf<Answer<"get", "/api/movies/{id}">>().toEqualTypeOf<MovieView>();
    expectTypeOf<Answer<"delete", "/api/movies/{id}">>().toEqualTypeOf<undefined>();
  });

  it("takes the options of its operation alone, and requires the ones it needs", () => {
    type Series = OptionsArgument<"patch", "/api/series/{id}", unknown>;
    expectTypeOf<[{ path: { id: number }; body: { new_seasons: true } }]>().toExtend<Series>();
    expectTypeOf<[{ path: { id: number } }]>().not.toExtend<Series>();
    expectTypeOf<[{ path: { id: string }; body: { new_seasons: true } }]>().not.toExtend<Series>();
    expectTypeOf<[{ path: { id: number }; body: { new_seasons: 1 } }]>().not.toExtend<Series>();

    expectTypeOf<[]>().toExtend<OptionsArgument<"get", "/api/movies", unknown>>();
    expectTypeOf<[]>().not.toExtend<OptionsArgument<"get", "/api/library/search", unknown>>();
  });

  it("lets only an optional filter be undefined", () => {
    type Requests = OptionsArgument<"get", "/api/admin/requests", unknown>;
    type Search = OptionsArgument<"get", "/api/library/search", unknown>;
    expectTypeOf<[{ query: { status: undefined } }]>().toExtend<Requests>();
    expectTypeOf<[{ query: { q: undefined } }]>().not.toExtend<Search>();
    expectTypeOf<[{ query: { q: string } }]>().toExtend<Search>();
  });

  it("refuses a filter the operation does not have in a query built before the call", () => {
    function request<M extends Method, P extends PathOf<M>, Q>(
      _method: M,
      _path: P,
      ..._options: OptionsArgument<M, P, Q>
    ) {}
    const page = { limit: 50, offset: 0 };
    const sorted = { ...page, sort: "path" };
    request("get", "/api/library/scan/review", { query: page });
    // @ts-expect-error the review queue has no filter `sort`.
    request("get", "/api/library/scan/review", { query: sorted });

    type Either = { limit: number } | { offset: number; sort: string };
    expectTypeOf<[{ query: Either }]>().not.toExtend<
      OptionsArgument<"get", "/api/library/scan/review", Either>
    >();
  });
});
