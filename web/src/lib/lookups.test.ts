import { QueryClient } from "@tanstack/react-query";
import { describe, expect, it } from "vitest";

import { forgetInLookups } from "@/lib/lookups";
import { queryKeys } from "@/lib/queryKeys";
import { DUNE, OK_COMPUTER, RADIOHEAD, SEVERANCE } from "@/test/add-title";

const held = (id: number) => ({ library: { id, held: true } });

function answered(): QueryClient {
  const queryClient = new QueryClient();
  queryClient.setQueryData(queryKeys.movieLookup("dune", undefined), [
    { ...DUNE, ...held(1) },
    { ...DUNE, tmdb_id: 1, ...held(2) },
  ]);
  queryClient.setQueryData(queryKeys.seriesLookup("severance", undefined), [
    { ...SEVERANCE, ...held(1) },
  ]);
  queryClient.setQueryData(queryKeys.artistLookup("radiohead"), [{ ...RADIOHEAD, ...held(1) }]);
  queryClient.setQueryData(queryKeys.albumLookup("ok computer"), [
    { ...OK_COMPUTER, ...held(1), artist_id: 1 },
  ]);
  return queryClient;
}

// What each answered row says of the library: the title it stands for and the artist it goes to.
function rows(queryClient: QueryClient) {
  const read = (key: readonly unknown[]) =>
    queryClient
      .getQueryData<{ library: { id: number } | null; artist_id?: number | null }[]>(key)
      ?.map(({ library, artist_id }) => [library?.id ?? null, artist_id ?? null]);
  return {
    movies: read(queryKeys.movieLookup("dune", undefined)),
    series: read(queryKeys.seriesLookup("severance", undefined)),
    artists: read(queryKeys.artistLookup("radiohead")),
    albums: read(queryKeys.albumLookup("ok computer")),
  };
}

describe("forgetInLookups", () => {
  const BEFORE = rows(answered());

  it.each([
    [
      "movie",
      {
        movies: [
          [null, null],
          [2, null],
        ],
      },
    ],
    ["series", { series: [[null, null]] }],
    ["artist", { artists: [[null, null]], albums: [[null, null]] }],
    ["album", { albums: [[null, 1]] }],
  ] as const)("takes a deleted %s out of the rows that stand for it alone", (kind, after) => {
    const queryClient = answered();
    forgetInLookups(queryClient, { kind, id: 1 });
    expect(rows(queryClient)).toEqual({ ...BEFORE, ...after });
  });
});
