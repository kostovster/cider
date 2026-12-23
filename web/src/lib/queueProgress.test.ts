import { describe, expect, it } from "vitest";

import type { QueueItemView, QueueStateView } from "@/lib/api";
import {
  downloadProgressByAlbum,
  downloadProgressByArtist,
  downloadProgressByMovie,
  downloadProgressBySeries,
  inListOrder,
  queueParts,
} from "@/lib/queueProgress";

function item(overrides: Partial<QueueItemView>): QueueItemView {
  return {
    id: "hash",
    name: "release",
    client: "qbit",
    category: "movies",
    progress: 0.5,
    state: { kind: "downloading" } satisfies QueueStateView,
    size_bytes: 100,
    downloaded_bytes: 50,
    speed_bytes_per_sec: 0,
    save_path: "/data",
    ...overrides,
  };
}

const MIXED = [
  item({ id: "failed", state: { kind: "errored", reason: "x" } }),
  item({ id: "waiting", state: { kind: "queued" } }),
  item({ id: "done", state: { kind: "completed" } }),
  item({ id: "held", state: { kind: "paused" } }),
  item({ id: "first" }),
  item({ id: "finishing", state: { kind: "relocating" } }),
  item({ id: "second" }),
];

describe("queueParts", () => {
  it("counts what downloads, waits and is paused, a part each", () => {
    expect(queueParts(MIXED)).toEqual(["2 downloading", "1 queued", "1 paused"]);
  });

  it("leaves out a state no download is in", () => {
    expect(queueParts([item({ state: { kind: "queued" } })])).toEqual(["1 queued"]);
    expect(queueParts([item({ state: { kind: "relocating" } })])).toEqual([]);
  });
});

describe("inListOrder", () => {
  it("puts the moving downloads first and leaves out the finished ones", () => {
    expect(inListOrder(MIXED).map(({ id }) => id)).toEqual([
      "first",
      "second",
      "finishing",
      "waiting",
      "held",
      "failed",
    ]);
  });
});

describe("downloadProgressByMovie", () => {
  it("maps each downloading item to its movie fraction", () => {
    const map = downloadProgressByMovie([
      item({ id: "a", movie_id: 7, progress: 0.42 }),
      item({ id: "b", movie_id: 9, progress: 0.9 }),
    ]);
    expect(map.get(7)).toBe(0.42);
    expect(map.get(9)).toBe(0.9);
    expect(map.size).toBe(2);
  });

  it("ignores items with no resolved movie id", () => {
    const map = downloadProgressByMovie([
      item({ id: "a", progress: 0.5 }),
      item({ id: "b", series_id: 3, progress: 0.5 }),
    ]);
    expect(map.size).toBe(0);
  });

  it("only counts actively-downloading items, not paused, queued, or relocating ones", () => {
    // A `relocating` item is byte-complete and no longer transferring (its
    // download finished; the client is moving the files), so it drives no
    // live poster percentage — its "downloading" dot comes from the backend
    // library state, not from a transfer fraction here.
    const map = downloadProgressByMovie([
      item({ id: "a", movie_id: 7, progress: 0.3, state: { kind: "paused" } }),
      item({ id: "b", movie_id: 9, progress: 0.3, state: { kind: "queued" } }),
      item({ id: "c", movie_id: 5, progress: 1, state: { kind: "relocating" } }),
    ]);
    expect(map.size).toBe(0);
  });
});

describe("downloadProgressBySeries", () => {
  it("aggregates a series' downloading items as their mean progress", () => {
    // A series is downloading when any of its episodes' items match series_id;
    // its poster fraction is the mean of those items.
    const map = downloadProgressBySeries([
      item({ id: "a", series_id: 2, progress: 0.2 }),
      item({ id: "b", series_id: 2, progress: 0.6 }),
      item({ id: "c", series_id: 5, progress: 1 }),
    ]);
    expect(map.get(2)).toBeCloseTo(0.4);
    expect(map.get(5)).toBe(1);
    expect(map.size).toBe(2);
  });
});

describe("downloadProgressByArtist", () => {
  it("aggregates an artist's downloading items as their mean progress", () => {
    const map = downloadProgressByArtist([
      item({ id: "a", artist_id: 2, progress: 0.2 }),
      item({ id: "b", artist_id: 2, progress: 0.6 }),
      item({ id: "c", artist_id: 5, progress: 1 }),
    ]);
    expect(map.get(2)).toBeCloseTo(0.4);
    expect(map.get(5)).toBe(1);
    expect(map.size).toBe(2);
  });

  it("ignores items with no resolved artist id", () => {
    const map = downloadProgressByArtist([
      item({ id: "a", progress: 0.5 }),
      item({ id: "b", album_id: 3, progress: 0.5 }),
    ]);
    expect(map.size).toBe(0);
  });
});

describe("downloadProgressByAlbum", () => {
  it("averages the downloading items that resolved to each album", () => {
    const map = downloadProgressByAlbum([
      item({ id: "a", artist_id: 1, album_id: 2, progress: 0.4 }),
      item({ id: "b", artist_id: 1, album_id: 2, progress: 0.6 }),
      item({ id: "c", artist_id: 1, album_id: 3, progress: 0.9 }),
      item({ id: "d", artist_id: 1, progress: 0.1 }),
      item({ id: "e", album_id: 4, progress: 0.3, state: { kind: "queued" } }),
    ]);
    expect(map.get(2)).toBeCloseTo(0.5);
    expect(map.get(3)).toBe(0.9);
    expect(map.size).toBe(2);
  });
});
