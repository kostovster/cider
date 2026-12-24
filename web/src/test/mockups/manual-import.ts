import type { AlbumDetailView, ManualImportDownloadView, ManualImportFileView } from "@/lib/api";
import { makeAlbum, makeAlbumDetail, makeTrackView } from "@/test/fixtures";
import { unixDaysFrom } from "@/test/mockups/measures";

const MI_ALBUM_ID = 1064;
const MI_ARTIST_ID = 214;
const MI_ARTIST = "Roni Size / Reprazent";
const MI_TRACK_ID = 5000;
const MI_HELD_GRAB = 9101;
const MI_HELD_TITLE = "In the Møde";

// The R3-06 album's 18 tracks: number, title, length in seconds. Tracks 17 and 18 are missing.
const MI_TRACKS: readonly (readonly [number, string, number])[] = [
  [1, "Railing, Part 2", 389],
  ...Array.from({ length: 11 }, (_, i) => [i + 2, `Track ${i + 2}`, 300] as const),
  [13, "Dirty Beats", 341],
  [14, "Track 14", 300],
  [15, "Centre of the Storm", 458],
  [16, "Idi Banashapan", 252],
  [17, "Snapshot", 262],
  [18, "Play the Game", 110],
];

// The R3-06 mockup's album, "In the Møde": 16 of 18 tracks, 17 and 18 missing.
export function makeManualImportAlbum(): AlbumDetailView {
  return makeAlbumDetail({
    album: makeAlbum({
      id: MI_ALBUM_ID,
      artist_id: MI_ARTIST_ID,
      title: "In the Møde",
      released_at: "2000-10-09T00:00:00Z",
      track_count: 18,
      have_track_count: 16,
      state: "missing",
    }),
    artist_id: MI_ARTIST_ID,
    artist_name: MI_ARTIST,
    tracks: MI_TRACKS.map(([number, title, secs]) =>
      makeTrackView({
        id: MI_TRACK_ID + number,
        number,
        title,
        duration_ms: secs * 1000,
        has_file: number <= 16,
        state: number <= 16 ? "available" : "missing",
      }),
    ),
  });
}

// The R3-06 mockup's two downloads of "In the Møde", grabbed 5 and 3 days before `now`.
export function makeManualImportDownloads(now: Date): ManualImportDownloadView[] {
  return [
    {
      grab_id: MI_HELD_GRAB,
      release_title: MI_HELD_TITLE,
      client: "slskd",
      grabbed_at: unixDaysFrom(now, -5),
      file_count: 48,
      size_bytes: 1_600_000_000,
    },
    {
      grab_id: 9102,
      release_title: "(2000) In the Møde",
      client: "slskd",
      grabbed_at: unixDaysFrom(now, -3),
      file_count: 16,
      size_bytes: 518_000_000,
    },
  ];
}

type MiPlacement = ManualImportFileView["placement"];

// The R3-06 mockup's first download: three copies of each song, 48 files. The copies of tracks 1 to 13 and of Centre of the Storm keep their tracks' files; Snapshot and Play the Game, tagged 15 and 16, fill the empty tracks 17 and 18 by title, the first copy proposed.
export function makeManualImportFiles(): ManualImportFileView[] {
  const songs: {
    tag: number;
    title: string;
    track: number;
    bytes: readonly [number, number, number];
  }[] = [
    ...MI_TRACKS.slice(0, 13).map(([number, title]) => ({
      tag: number,
      title,
      track: number,
      bytes: [33_100_000, 33_100_000, 34_600_000] as const,
    })),
    {
      tag: 14,
      title: "Centre of the Storm",
      track: 15,
      bytes: [52_400_000, 52_400_000, 55_000_000],
    },
    { tag: 15, title: "Snapshot", track: 17, bytes: [30_700_000, 30_700_000, 32_400_000] },
    { tag: 16, title: "Play the Game", track: 18, bytes: [13_100_000, 13_100_000, 14_200_000] },
  ];
  const padded = (n: number) => String(n).padStart(2, "0");
  const copies = songs.flatMap((song) => [
    {
      song,
      bytes: song.bytes[0],
      name: `${padded(song.tag)} Roni Size & Reprazent - ${song.title}.flac`,
    },
    {
      song,
      bytes: song.bytes[1],
      name: `${padded(song.tag)} Roni Size & Reprazent - ${song.title}_6392920848${padded(song.tag)}21332.flac`,
    },
    {
      song,
      bytes: song.bytes[2],
      name: `Roni Size + Reprazent - In the Møde - ${padded(song.tag)} - ${song.title}.flac`,
    },
  ]);
  copies.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  const proposed = new Set<number>();
  return copies.map(({ song, bytes, name }, index) => {
    const trackId = MI_TRACK_ID + song.track;
    let placement: MiPlacement;
    if (song.track <= 16) {
      placement = { kind: "keeps", track_id: trackId };
    } else if (proposed.has(trackId)) {
      placement = { kind: "also_fits", track_id: trackId };
    } else {
      proposed.add(trackId);
      placement = { kind: "fills", track_id: trackId, by: "title" };
    }
    return {
      index,
      token: `token-${index}`,
      name,
      size_bytes: bytes,
      title: song.title,
      disc: 1,
      track: song.tag,
      placement,
    };
  });
}
