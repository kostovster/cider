/**
 * Manual-import form schema and adapters: the non-UI half of
 * `ManualImportDialog`. Each listed file of a download maps to one album track
 * or to none; at least one file must map, and no two files to one track.
 */
import { z } from "zod";

import type {
  AlbumDetailView,
  ManualImportFileView,
  ManualImportRequest,
  ManualImportResultView,
  ProposedByView,
  RefusalReasonView,
  TrackView,
} from "@/lib/api";
import { counted } from "@/lib/format";
import { trackNumber } from "@/lib/musicMeta";

/** The value of a file left out of the import. */
export const SKIP_FILE = "skip";

export const manualImportSchema = z
  .object({
    files: z.array(
      z.object({
        index: z.number().int().nonnegative(),
        token: z.string().min(1),
        trackId: z.string(),
      }),
    ),
  })
  .superRefine((values, ctx) => {
    const chosen = values.files.map((file) => file.trackId).filter((id) => id !== SKIP_FILE);
    if (chosen.length === 0) {
      ctx.addIssue({
        code: "custom",
        path: ["files"],
        message: "Choose a track for at least one file.",
      });
    } else if (new Set(chosen).size !== chosen.length) {
      ctx.addIssue({
        code: "custom",
        path: ["files"],
        message: "Two files are set to the same track. Choose a different track for one of them.",
      });
    }
  });

export type ManualImportValues = z.infer<typeof manualImportSchema>;

/** The form's starting values: each file on the track the matcher proposed, else left out. */
export function valuesFromFiles(files: readonly ManualImportFileView[]): ManualImportValues {
  return {
    files: files.map((file) => ({
      index: file.index,
      token: file.token,
      trackId: file.placement.kind === "fills" ? String(file.placement.track_id) : SKIP_FILE,
    })),
  };
}

/** The request body for the files mapped to a track; left-out files are not sent. */
export function buildManualImportRequest(values: ManualImportValues): ManualImportRequest {
  return {
    files: values.files
      .filter((file) => file.trackId !== SKIP_FILE)
      .map((file) => ({ index: file.index, token: file.token, track_id: Number(file.trackId) })),
  };
}

/** How many files an import of `values` sends. */
export function importCount(values: ManualImportValues): number {
  return values.files.filter((file) => file.trackId !== SKIP_FILE).length;
}

/** The album as the dialog's header names it: "In the Møde · Roni Size / Reprazent". */
export function albumContext(album: AlbumDetailView | undefined): string | null {
  return album ? `${album.album.title} · ${album.artist_name}` : null;
}

/** A track as the picker names it: "2. Dogs", or "2-1. Dogs" on a multi-disc album. */
export function trackLabel(track: TrackView, multiDisc: boolean): string {
  return `${trackNumber(track, multiDisc)}. ${track.title}`;
}

/** A listed file and its position in the listing, which the form's values follow. */
export interface ListedFile {
  readonly file: ManualImportFileView;
  readonly position: number;
}

/** An empty track the listing proposes files for: the proposed one first, then the others. */
export interface FillCard {
  readonly track: TrackView;
  readonly files: readonly ListedFile[];
  readonly by: ProposedByView | null;
}

/** A track that already holds a file, and the listed files that name it. */
export interface KeptTrack {
  readonly track: TrackView;
  readonly files: readonly ManualImportFileView[];
}

interface FileGroups {
  readonly fills: readonly FillCard[];
  readonly kept: readonly KeptTrack[];
  readonly unplaced: readonly ListedFile[];
}

/**
 * The listing grouped by what an import would do with each file, in track order; a file
 * placed on a track the album no longer lists counts as unplaced.
 */
export function groupFiles(
  files: readonly ManualImportFileView[],
  tracks: readonly TrackView[],
): FileGroups {
  const fills = new Map<number, ListedFile[]>();
  const kept = new Map<number, ManualImportFileView[]>();
  const known = new Set(tracks.map((track) => track.id));
  const unplaced: ListedFile[] = [];
  files.forEach((file, position) => {
    const { placement } = file;
    if (placement.kind === "unplaced" || !known.has(placement.track_id)) {
      unplaced.push({ file, position });
    } else if (placement.kind === "keeps") {
      kept.set(placement.track_id, [...(kept.get(placement.track_id) ?? []), file]);
    } else {
      const listed = fills.get(placement.track_id) ?? [];
      const entry = { file, position };
      fills.set(
        placement.track_id,
        placement.kind === "fills" ? [entry, ...listed] : [...listed, entry],
      );
    }
  });
  return {
    fills: tracks.flatMap((track) => {
      const listed = fills.get(track.id);
      if (listed === undefined) {
        return [];
      }
      const first = listed[0]?.file.placement;
      return [{ track, files: listed, by: first?.kind === "fills" ? first.by : null }];
    }),
    kept: tracks.flatMap((track) => {
      const listed = kept.get(track.id);
      return listed === undefined ? [] : [{ track, files: listed }];
    }),
    unplaced,
  };
}

/** How many listed files the kept tracks' files keep out of the import. */
export function keptFileCount(kept: readonly KeptTrack[]): number {
  return kept.reduce((sum, { files }) => sum + files.length, 0);
}

interface KeptRun {
  readonly first: TrackView;
  readonly last: TrackView;
  readonly perTrack: number;
  readonly tracks: number;
}

/** Consecutive kept tracks on one disc with as many files each, as one line. */
export function keptRuns(kept: readonly KeptTrack[]): KeptRun[] {
  const runs: KeptRun[] = [];
  for (const { track, files } of kept) {
    const run = runs.at(-1);
    if (
      run !== undefined &&
      run.last.disc_number === track.disc_number &&
      run.last.number + 1 === track.number &&
      run.perTrack === files.length
    ) {
      runs[runs.length - 1] = { ...run, last: track, tracks: run.tracks + 1 };
    } else {
      runs.push({ first: track, last: track, perTrack: files.length, tracks: 1 });
    }
  }
  return runs;
}

/** A run's tracks: "15", or "1 to 13". */
export function runNumbers(run: KeptRun, multiDisc: boolean): string {
  const first = trackNumber(run.first, multiDisc);
  return run.tracks === 1 ? first : `${first} to ${trackNumber(run.last, multiDisc)}`;
}

/** A run's titles: "Centre of the Storm", or "Railing, Part 2 … Dirty Beats". */
export function runTitles(run: KeptRun): string {
  return run.tracks === 1 ? run.first.title : `${run.first.title} … ${run.last.title}`;
}

/** A run's files: "3 files", or "39 files, 3 of each". */
export function runFilesText(run: KeptRun): string {
  const total = filesText(run.perTrack * run.tracks);
  return run.tracks > 1 && run.perTrack > 1 ? `${total}, ${run.perTrack} of each` : total;
}

/** The download's line beside its name: "48 files · 2 tracks to fill". */
export function toFillText(files: number, tracks: number): string {
  return `${filesText(files)} · ${counted(tracks, "track")} to fill`;
}

const MATCHED_BY: Record<ProposedByView, string> = {
  number: "Matched by track number",
  title: "Matched by title",
  recording: "Matched by recording id",
};

/** What placed a file on its track, as the card's tag reads it. */
export function matchedByText(by: ProposedByView): string {
  return MATCHED_BY[by];
}

/**
 * Why a file matched by title sits on another track than its tag names:
 * "Tagged track 15; the album's track 15 is Centre of the Storm.", or null when
 * the tag names this track, names none, or names a track the album lacks.
 */
export function taggedElsewhereText(
  file: ManualImportFileView,
  track: TrackView,
  tracks: readonly TrackView[],
  multiDisc: boolean,
): string | null {
  if (file.track === null || (file.track === track.number && file.disc === track.disc_number)) {
    return null;
  }
  const tagged = tracks.find(
    (other) => other.number === file.track && other.disc_number === file.disc,
  );
  if (tagged === undefined) {
    return null;
  }
  const number = trackNumber(tagged, multiDisc);
  return `Tagged track ${number}; the album's track ${number} is ${tagged.title}.`;
}

const REFUSAL_TEXT: Record<RefusalReasonView, string> = {
  no_album: "the album is no longer in the library",
  no_track_number: "no track number in its tags or name, and its title matches no single track",
  no_slot: "the album has no track at its disc and number",
  title_disagrees: "its title doesn't match the track at its disc and number",
  untitled: "it has no title tag to compare with the track at its disc and number",
};

/** Why cider did not match a file, in plain English. */
export function refusalText(reason: RefusalReasonView): string {
  return `Cider didn't match this file: ${REFUSAL_TEXT[reason]}.`;
}

/** A count of files: "1 file", "48 files". */
export function filesText(count: number): string {
  return counted(count, "file");
}

/** One line summing up an import's per-file outcomes. */
export function importSummary(results: readonly ManualImportResultView[]): string {
  const count = (outcome: ManualImportResultView["outcome"]) =>
    results.filter((result) => result.outcome === outcome).length;
  const imported = count("imported") + count("already_landed");
  const kept = count("occupied") + count("conflict");
  const parts = [`Imported ${filesText(imported)}`];
  if (kept > 0) {
    parts.push(
      `${counted(kept, "track")} already had a file, which ${kept === 1 ? "was" : "were"} kept`,
    );
  }
  return `${parts.join(". ")}.`;
}
