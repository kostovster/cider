import type { DownloadsView, QueueItemView, TitleDayView } from "@/lib/api";
import { addDays, dayKey } from "@/lib/calendarDates";
import { makeQueueItem, makeStuckGrab, makeTitleDay } from "@/test/fixtures";
import { unixDaysFrom } from "@/test/mockups/measures";

const MEGABYTE = 1_000_000;

function downloadingMockup(): QueueItemView[] {
  return [
    makeQueueItem({
      id: "q-lanquidity",
      name: "Sun Ra - Lanquidity (1978) [FLAC]",
      client: "slskd",
      title: "Lanquidity",
      artist: "Sun Ra",
      album_id: 501,
      artist_id: 51,
      state: { kind: "downloading" },
      progress: 0.6,
      downloaded_bytes: 284 * MEGABYTE,
      size_bytes: 471 * MEGABYTE,
      speed_bytes_per_sec: 1.2 * MEGABYTE,
      eta_secs: 180,
    }),
    makeQueueItem({
      id: "q-none-shall-escape",
      name: "Johnny Clarke - None Shall Escape (1975) FLAC",
      client: "qBittorrent",
      title: "None Shall Escape",
      artist: "Johnny Clarke",
      album_id: 502,
      artist_id: 52,
      state: { kind: "downloading" },
      progress: 0.63,
      downloaded_bytes: 412 * MEGABYTE,
      size_bytes: 655 * MEGABYTE,
      speed_bytes_per_sec: 2.1 * MEGABYTE,
      eta_secs: 120,
    }),
  ];
}

const STUCK_MOCKUP = [
  { id: 701, artist: "Jeff Mills and Rafael Leafar", album: "The Override Switch", days: 4 },
  { id: 702, artist: "Roni Size and Reprazent", album: "In the Møde", days: 5 },
  { id: 703, artist: "Matthew Dear", album: "Asa Breed", days: 4 },
] as const;

// The R2-08 mockup's queue: two downloads in flight and the three stuck grabs, still listed by slskd.
export function makeDownloadsQueueMockup(): QueueItemView[] {
  return [
    ...downloadingMockup(),
    ...STUCK_MOCKUP.map(({ id, artist, album }) =>
      makeQueueItem({
        id: `q-${id}`,
        name: `${artist} - ${album}`,
        client: "slskd",
        title: album,
        artist,
        album_id: id,
        state: { kind: "downloading" },
        size_bytes: 300 * MEGABYTE,
      }),
    ),
  ];
}

// The R2-08 mockup's stuck grabs, `now` being the day it was drawn, and the titles that got nothing.
export function makeDownloadsMockup(now: Date): DownloadsView {
  return {
    stuck: STUCK_MOCKUP.map(({ id, artist, album, days }) =>
      makeStuckGrab({
        grab_id: id,
        title: `${artist} - ${album}`,
        target: { kind: "album", id },
        client: "slskd",
        queue_id: `q-${id}`,
        grabbed_at: unixDaysFrom(now, -days),
      }),
    ),
    titles_got_nothing: 37,
  };
}

const NO_SONG = "the download holds no copy of the wanted track";
const REFUSED_BY_PEER =
  "download client reported an error: no file transferred: 5 rejected by the peer";

// The drawn History, newest first: every way a day ends, for each library.
export function makeHistoryMockup(now: Date): TitleDayView[] {
  const album = (artist: string, title: string, rest: Partial<TitleDayView>) =>
    makeTitleDay({ mediaType: "album", artist, title, ...rest });
  const on = (days: number) => dayKey(addDays(now, days));
  return [
    album("CASCADE", "MONSTER'S CAMP", { key: "h1", day: on(0), titleId: 31, count: 12 }),
    album("La Fine Équipe", "Just a Lil’ Beat, Vol. 1", {
      key: "h2",
      day: on(0),
      titleId: 32,
      count: 16,
    }),
    album("Mr. Scruff", "Mr. Scruff", {
      key: "h3",
      day: on(0),
      titleId: 33,
      outcome: "looking",
      count: 0,
      copies: 2,
      reasons: [
        { reason: NO_SONG, copies: 1 },
        { reason: "completed download imported no new files across repeated ticks", copies: 1 },
      ],
    }),
    album("La Fine Équipe", "Moral D'Acier", {
      key: "h4",
      day: on(0),
      titleId: 34,
      outcome: "looking",
      count: 0,
      copies: 1,
      reasons: [{ reason: REFUSED_BY_PEER, copies: 1 }],
    }),
    album("Nightmares on Wax", "The EXP Tapes 86–97: Volume 7", {
      key: "h5",
      day: on(-1),
      titleId: 35,
      copies: 1,
    }),
    makeTitleDay({
      key: "h6",
      day: on(-1),
      mediaType: "series",
      titleId: 36,
      episodeId: 361,
      title: "Tulsa King",
      seasonNumber: 4,
      episodeNumber: 4,
      episodeTitle: "Square One",
    }),
    makeTitleDay({
      key: "h7",
      day: on(-2),
      mediaType: "series",
      titleId: 37,
      title: "The Promised Land",
      count: 8,
    }),
    makeTitleDay({ key: "h8", day: on(-3), titleId: 38, title: "Dune", outcome: "upgraded" }),
    album("Furney", "Every Word", {
      key: "h9",
      day: on(-3),
      titleId: 39,
      outcome: "arrived_later",
      count: 0,
      copies: 2,
      reasons: [
        { reason: "download client reported an error: no file transferred", copies: 1 },
        { reason: NO_SONG, copies: 1 },
      ],
    }),
    album("Blu", "Afrika", {
      key: "h10",
      day: on(-4),
      titleId: 40,
      outcome: "got_nothing",
      count: 0,
      copies: 3,
      reasons: [{ reason: "stalled: no download progress within the stall TTL", copies: 3 }],
    }),
  ];
}
