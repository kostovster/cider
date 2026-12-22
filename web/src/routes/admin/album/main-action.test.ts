import { describe, expect, it } from "vitest";

import type { AlbumView, TrackView } from "@/lib/api";
import { albumMainAction, type AlbumMainAction } from "@/routes/admin/album/main-action";
import { makeAlbum, makeAlbumDetail, makeTrackView } from "@/test/fixtures";

type State = TrackView["state"];

interface AlbumCase {
  readonly album: Partial<AlbumView>;
  readonly tracks: readonly State[];
  readonly action: AlbumMainAction["kind"] | null;
}

const UNWATCHED = { monitored: false, mb_id: "b1392450-e666-3926-a536-22c65f834433" } as const;

const CASES: Readonly<Record<string, AlbumCase>> = {
  "not watched, no track list": {
    album: { ...UNWATCHED, state: "upcoming" },
    tracks: [],
    action: "get",
  },
  "not watched, nothing on disk": {
    album: { ...UNWATCHED, state: "missing", track_count: 2 },
    tracks: ["missing", "missing"],
    action: "get",
  },
  "not watched, dated ahead": {
    album: { ...UNWATCHED, state: "upcoming", released_at: "2099-01-01T00:00:00Z" },
    tracks: [],
    action: "get",
  },
  "not watched, held in part": {
    album: { ...UNWATCHED, state: "missing", track_count: 2, have_track_count: 1 },
    tracks: ["available", "missing"],
    action: "get_missing",
  },
  "not watched, complete": {
    album: { ...UNWATCHED, state: "available", track_count: 1, have_track_count: 1 },
    tracks: ["available"],
    action: null,
  },
  "2 of 6 tracks held, all optional": {
    album: { ...UNWATCHED, state: "available", track_count: 6, have_track_count: 2 },
    tracks: ["available", "available", "optional", "optional", "optional", "optional"],
    action: null,
  },
  "nothing held, every track optional": {
    album: { ...UNWATCHED, state: "upcoming", track_count: 2 },
    tracks: ["optional", "optional"],
    action: null,
  },
  "not watched and without a MusicBrainz id": {
    album: { ...UNWATCHED, mb_id: null, state: "upcoming" },
    tracks: [],
    action: null,
  },
  "a download running, not watched": {
    album: { ...UNWATCHED, state: "downloading", track_count: 1 },
    tracks: ["downloading"],
    action: null,
  },
  "watched and missing": {
    album: { monitored: true, state: "missing", track_count: 1 },
    tracks: ["missing"],
    action: "search",
  },
  "watched, dated ahead or without a track list": {
    album: { monitored: true, state: "upcoming" },
    tracks: [],
    action: null,
  },
  "watched, a download running": {
    album: { monitored: true, state: "downloading", track_count: 1 },
    tracks: ["downloading"],
    action: null,
  },
};

describe("albumMainAction", () => {
  it.each(Object.entries(CASES))("of an album %s", (_, { album, tracks, action }) => {
    const detail = makeAlbumDetail({
      album: makeAlbum(album),
      tracks: tracks.map((state, i) => makeTrackView({ id: i + 1, number: i + 1, state })),
    });

    expect(albumMainAction(detail)?.kind ?? null).toBe(action);
  });

  it("names the album's own release group to get", () => {
    const detail = makeAlbumDetail({
      album: makeAlbum({ ...UNWATCHED, state: "upcoming" }),
      tracks: [],
    });

    expect(albumMainAction(detail)).toEqual({ kind: "get", releaseGroup: UNWATCHED.mb_id });
  });
});
