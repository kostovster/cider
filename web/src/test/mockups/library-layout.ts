import type { LibraryLayoutView, StayReasonView } from "@/lib/api";

type FolderChange = LibraryLayoutView["folders"][number];
type NameChange = LibraryLayoutView["song_names"][number];
type StayingAlbum = LibraryLayoutView["staying"][number];

// Made-up albums, in the ways a tidy-up finds them: named the old way, under another artist
// spelling, without a year, spread over two folders, in another writing.
const FOLDERS: readonly Omit<FolderChange, "album_id">[] = [
  {
    old_folders: ["Anna Vale/Anna Vale - Harbour"],
    folder: "Anna Vale/Harbour (2021)",
    songs: 1,
  },
  {
    old_folders: ["Anna Vale/anna vale - Slow Ferry"],
    folder: "Anna Vale/Slow Ferry (2015)",
    songs: 1,
  },
  {
    old_folders: ["Vale & Marsh/Tidewater (Vale Remix)"],
    folder: "Anna Vale/Tidewater (Vale remix) (2018)",
    songs: 1,
  },
  {
    old_folders: ["Bright Cellar/Paper Moons CD1", "Bright Cellar/Paper Moons CD2"],
    folder: "Bright Cellar/Paper Moons (2009)",
    songs: 23,
  },
  {
    old_folders: ["Bright Cellar/Night Desk, Extras"],
    folder: "Bright Cellar/Night Desk Extras (2013)",
    songs: 16,
  },
  {
    old_folders: ["Copper Atlas/Meridian Two (2023)"],
    folder: "Copper Atlas/Meridian, Two (2023)",
    songs: 8,
  },
  {
    old_folders: ["Copperatlas/Give It Back"],
    folder: "Copper Atlas/Give It Back (2015)",
    songs: 1,
  },
  {
    old_folders: ["Various Artists/Late Radio Vol. 3"],
    folder: "Compilations/Late Radio, Vol. 3 (2004)",
    songs: 18,
  },
  {
    old_folders: ["The Long Afternoon Orchestra/We Walked The Slow Road Home… And Back (2016)"],
    folder: "The Long Afternoon Orchestra/We walked the slow road home… and back (2016)",
    songs: 16,
  },
  {
    old_folders: ["Соня Вега/Соня Вега - Море"],
    folder: "Соня Вега/Море (2011)",
    songs: 10,
  },
  {
    old_folders: ["Quiet Engine/Signal2 - Afterglow"],
    folder: "Quiet Engine/Signal² - Afterglow (1999)",
    songs: 2,
  },
];

const SONG_NAMES: readonly Omit<NameChange, "album_id">[] = [
  {
    folder: "Anna Vale/Small Hours & Tides (2020)",
    songs: 36,
    old_name: "Anna Vale - Small Hours & Tides - 01 - Half-light.m4a",
    new_name: "01 - Half-light.m4a",
  },
  {
    folder: "Anna Vale/Windowsill (2014)",
    songs: 5,
    old_name: "Anna Vale - Windowsill - 01 - Say When (Or Say Nothing!!).m4a",
    new_name: "01 - Say When (Or Say Nothing!?).m4a",
  },
  {
    folder: "Anna Vale/Água de Março à Noite (2023)",
    songs: 1,
    old_name: "Anna Vale - Água de Março à Noite - 01 - Água de Março à Noite.mp3",
    new_name: "01 - Água de Março à Noite.mp3",
  },
  {
    folder: "Bright Cellar/Two Rooms (2014)",
    songs: 24,
    old_name: "CD1/01.flac",
    new_name: "01-01 - Front Room.flac",
  },
  {
    folder: "Copper Atlas/Longitude (2017)",
    songs: 14,
    old_name: "Copper Atlas - Longitude - 01 - Departure Lounge.flac",
    new_name: "01 - Departure Lounge.flac",
  },
];

/** One reason of every kind, the ones about several songs with one and with more. */
export const EVERY_STAY_REASON: readonly StayReasonView[] = [
  { kind: "unknown_songs", first: "02 Paper Boats.mp3", more: 1 },
  { kind: "unknown_songs", first: "05 - Lamplight.mp3", more: 0 },
  { kind: "unknown_songs", first: "03 - Undertow (Night Mix).mp3", more: 3 },
  { kind: "other_titles", first: "04 - Static.flac", more: 2 },
  { kind: "other_titles", first: "07 - Echo.flac", more: 0 },
  { kind: "unknown_artists", first: "01 - Arrival.mp3", more: 13 },
  { kind: "unknown_artists", first: "01 - Arrival.mp3", more: 0 },
  { kind: "name_wanted_twice", name: "03 - Interlude.flac" },
  { kind: "name_held", name: "01 - Intro.flac" },
  { kind: "name_too_long", name: "11 - The Longest Song Name Anyone Ever Gave a Song.flac" },
  { kind: "song_missing", name: "09 - Gone.mp3" },
  { kind: "no_plain_file", name: "02 - Shortcut.flac" },
  { kind: "outside_library", path: "/downloads/old/Moons/01 - Moons.flac" },
  { kind: "other_library_folder", path: "/music2/Anna Vale/Slow Ferry/01 - Slow Ferry.flac" },
  { kind: "link_refused", name: "01 - Low Tide.flac" },
  { kind: "unreadable" },
  { kind: "changed" },
];

// One folder for each reason above.
const STAYING: readonly string[] = [
  "Anna Vale/Northern Line",
  "Bright Cellar/Open Kitchen (1)",
  "Copper Atlas/Songs from the Attic (Chosen by Copper Atlas) [Quiet Harbour, 2021] FLAC",
  "Quiet Engine/Turbine (2008)",
  "The Long Afternoon Orchestra/Matinee",
  "Compilations/Late Radio, Vol. 1 (2002)",
  "Compilations/Late Radio, Vol. 2 (2003)",
  "Copper Atlas/Interludes",
  "Copper Atlas/Latitude (2012)",
  "Bright Cellar/The Whole Story So Far (2019)",
  "Anna Vale/Letters",
  "Quiet Engine/Relay (2001)",
  "Bright Cellar/Moons",
  "Anna Vale/Slow Ferry",
  "Vale & Marsh/Low Tide (2010)",
  "Соня Вега/Берег",
  "Quiet Engine/Idle (2006)",
];

function cycled<T extends object>(
  base: readonly T[],
  count: number,
  numbered: (row: T, turn: number) => T,
): (T & { album_id: number })[] {
  return Array.from({ length: count }, (_, i) => {
    const row = base[i % base.length];
    if (row === undefined) {
      throw new Error("a list of made-up albums is never empty");
    }
    const turn = Math.floor(i / base.length);
    return { ...(turn === 0 ? row : numbered(row, turn + 1)), album_id: i + 1 };
  });
}

/**
 * What a tidy-up of a made-up library would do, with so many albums in each list; `albums` is
 * those of the first two, `songs` all of theirs.
 */
export function makeLibraryLayout({
  folders = FOLDERS.length,
  songNames = SONG_NAMES.length,
  staying = EVERY_STAY_REASON.length,
}: { folders?: number; songNames?: number; staying?: number } = {}): LibraryLayoutView {
  const moved: FolderChange[] = cycled(FOLDERS, folders, (row, turn) => ({
    ...row,
    old_folders: row.old_folders.map((folder) => `${folder} ${turn}`),
    folder: row.folder.replace(" (", ` ${turn} (`),
  }));
  const renamed: NameChange[] = cycled(SONG_NAMES, songNames, (row, turn) => ({
    ...row,
    folder: row.folder.replace(" (", ` ${turn} (`),
  }));
  const kept: StayingAlbum[] = cycled(
    EVERY_STAY_REASON.map((reason, i) => ({
      folder: STAYING[i] ?? "",
      reason,
    })),
    staying,
    (row, turn) => ({ ...row, folder: `${row.folder} ${turn}` }),
  );
  const songs = [...moved, ...renamed].reduce((sum, row) => sum + row.songs, 0);
  return {
    albums: moved.length + renamed.length,
    songs,
    folders: moved,
    song_names: renamed,
    staying: kept,
    left_out: { albums: 0, folders: [] },
  };
}
