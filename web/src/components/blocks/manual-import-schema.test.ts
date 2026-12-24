import { describe, expect, it } from "vitest";

import type { ManualImportFileView } from "@/lib/api";
import {
  SKIP_FILE,
  groupFiles,
  importCount,
  keptFileCount,
  keptRuns,
  matchedByText,
  runFilesText,
  runNumbers,
  runTitles,
  toFillText,
  taggedElsewhereText,
  valuesFromFiles,
} from "@/components/blocks/manual-import-schema";
import { makeTrackView } from "@/test/fixtures";
import { makeManualImportAlbum, makeManualImportFiles } from "@/test/mockups/manual-import";

const ALBUM = makeManualImportAlbum();
const FILES = makeManualImportFiles();

function file(overrides: Partial<ManualImportFileView>): ManualImportFileView {
  return {
    index: 0,
    token: "token-0",
    name: "01.flac",
    size_bytes: 1,
    title: "One",
    disc: 1,
    track: 1,
    placement: { kind: "unplaced", reason: "no_slot" },
    ...overrides,
  };
}

describe("groupFiles", () => {
  it("puts the proposed copy first on each empty track and keeps the others beside it", () => {
    const groups = groupFiles(FILES, ALBUM.tracks);

    expect(groups.fills.map((card) => [card.track.number, card.by])).toEqual([
      [17, "title"],
      [18, "title"],
    ]);
    expect(groups.fills[0]?.files.map((listed) => listed.file.placement.kind)).toEqual([
      "fills",
      "also_fits",
      "also_fits",
    ]);
    expect(groups.kept.map((kept) => [kept.track.number, kept.files.length])).toEqual([
      ...Array.from({ length: 13 }, (_, i) => [i + 1, 3]),
      [15, 3],
    ]);
    expect(groups.unplaced).toEqual([]);
  });

  it("lists a file the matcher placed nowhere, or on a track the album no longer has", () => {
    const tracks = [makeTrackView({ id: 1, number: 1 })];
    const nowhere = file({ index: 0 });
    const gone = file({ index: 1, placement: { kind: "fills", track_id: 9, by: "number" } });

    expect(groupFiles([nowhere, gone], tracks)).toEqual({
      fills: [],
      kept: [],
      unplaced: [
        { file: nowhere, position: 0 },
        { file: gone, position: 1 },
      ],
    });
  });
});

describe("keptRuns", () => {
  it("joins consecutive tracks with as many files each, and breaks at a gap or another count", () => {
    const runs = keptRuns(groupFiles(FILES, ALBUM.tracks).kept);

    expect(runs.map((run) => [runNumbers(run, false), runTitles(run), runFilesText(run)])).toEqual([
      ["1 to 13", "Railing, Part 2 … Dirty Beats", "39 files, 3 of each"],
      ["15", "Centre of the Storm", "3 files"],
    ]);
  });

  it("starts a new run where the file count changes", () => {
    const tracks = [1, 2, 3].map((number) => makeTrackView({ id: number, number }));
    const keeps = (index: number, trackId: number) =>
      file({ index, placement: { kind: "keeps", track_id: trackId } });
    const kept = groupFiles([keeps(0, 1), keeps(1, 2), keeps(2, 2), keeps(3, 3)], tracks).kept;

    expect(keptRuns(kept).map((run) => [run.first.number, run.last.number])).toEqual([
      [1, 1],
      [2, 2],
      [3, 3],
    ]);
  });
});

describe("taggedElsewhereText", () => {
  const snapshot = ALBUM.tracks.find((track) => track.number === 17);

  it("names the track a title match's tag points at", () => {
    expect(snapshot).toBeDefined();
    if (snapshot === undefined) {
      return;
    }
    expect(taggedElsewhereText(file({ track: 15 }), snapshot, ALBUM.tracks, false)).toBe(
      "Tagged track 15; the album's track 15 is Centre of the Storm.",
    );
    expect(taggedElsewhereText(file({ track: 17 }), snapshot, ALBUM.tracks, false)).toBeNull();
    expect(taggedElsewhereText(file({ track: null }), snapshot, ALBUM.tracks, false)).toBeNull();
    expect(taggedElsewhereText(file({ track: 40 }), snapshot, ALBUM.tracks, false)).toBeNull();
  });
});

describe("keptFileCount and toFillText", () => {
  it("count the kept files once and name the tracks to fill", () => {
    expect(keptFileCount(groupFiles(FILES, ALBUM.tracks).kept)).toBe(42);
    expect([toFillText(48, 2), toFillText(1, 1)]).toEqual([
      "48 files · 2 tracks to fill",
      "1 file · 1 track to fill",
    ]);
  });
});

describe("matchedByText", () => {
  it("names what placed a file", () => {
    expect([matchedByText("title"), matchedByText("number"), matchedByText("recording")]).toEqual([
      "Matched by title",
      "Matched by track number",
      "Matched by recording id",
    ]);
  });
});

describe("importCount", () => {
  it("counts the files the listing proposes, one per empty track", () => {
    const values = valuesFromFiles(FILES);

    expect(importCount(values)).toBe(2);
    expect(importCount({ files: values.files.map((v) => ({ ...v, trackId: SKIP_FILE })) })).toBe(0);
  });
});
