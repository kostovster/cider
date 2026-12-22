import { useQueryClient } from "@tanstack/react-query";
import { Ellipsis, HardDrive } from "lucide-react";

import { api, type AlbumDetailView, type TrackFileView, type TrackView } from "@/lib/api";
import { commonFolder } from "@/lib/deleteFile";
import { FIND_RELEASES, FindReleasesIcon } from "@/lib/findReleases";
import { fileName, formatBytes, formatDuration } from "@/lib/format";
import { audioQualityLabel, isMultiDisc, trackNumber } from "@/lib/musicMeta";
import { libraryChip } from "@/lib/status";
import { cn } from "@/lib/utils";
import { invalidateLibrary } from "@/lib/ws";
import type { Layout } from "@/hooks/useLayout";
import { useDeleteFile } from "@/hooks/useDeleteFile";
import { TrackStatusCell } from "@/components/blocks/track-status-cell";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { HEAD_CELL, TABLE_CELL } from "@/components/blocks/library-list";
import { CARD_SURFACE } from "@/components/primitives/card-surface";

const NONE = "None";
// The drawn row actions are 16 px icons in --fg, where cider's ghost button is muted.
const ROW_ACTION = "text-foreground [&_svg:not([class*='size-'])]:size-4";

interface TrackFiles {
  readonly track: TrackView;
  readonly files: readonly TrackFileView[];
}

// A track may back several files (a copy per disc folder); they join by track id.
function withFiles(tracks: readonly TrackView[], files: readonly TrackFileView[]): TrackFiles[] {
  return tracks.map((track) => ({
    track,
    files: files.filter((file) => file.track_id === track.id),
  }));
}

function formatOf(files: readonly TrackFileView[]): string | null {
  if (files.length === 0) {
    return null;
  }
  const labels = new Set(
    files.map((file) => (file.quality ? audioQualityLabel(file.quality) : "Unknown")),
  );
  return [...labels].join(", ");
}

function sizeOf(files: readonly TrackFileView[]): string | null {
  return files.length === 0
    ? null
    : formatBytes(files.reduce((sum, file) => sum + file.size_bytes, 0));
}

interface TracksProps {
  detail: AlbumDetailView;
  files: readonly TrackFileView[];
  layout: Layout;
  onFindReleases: () => void;
}

/**
 * The album's tracklist with each track's file: a table from `lg` (File, Time, Format,
 * Size, a search on a missing track and the file's actions), else one row per track
 * with its state word on line 2; then the album's folder, when a file gives it.
 */
export function Tracks({ detail, files, layout, onFindReleases }: TracksProps) {
  const rows = withFiles(detail.tracks, files);
  const multiDisc = isMultiDisc(detail.tracks);
  const folder = commonFolder(files.map((file) => file.path));
  if (layout === "phone") {
    return (
      <>
        <ol
          aria-label="Tracks"
          className="divide-y divide-border rounded-lg border border-border bg-card shadow-card"
        >
          {rows.map((row) => (
            <PhoneTrack key={row.track.id} row={row} number={trackNumber(row.track, multiDisc)} />
          ))}
        </ol>
        {folder === null ? null : (
          <p className="mt-3 font-mono text-small wrap-anywhere text-muted-foreground">{folder}</p>
        )}
      </>
    );
  }
  return (
    <TrackTable
      detail={detail}
      rows={rows}
      multiDisc={multiDisc}
      folder={folder}
      onFindReleases={onFindReleases}
    />
  );
}

function PhoneTrack({ row, number }: { row: TrackFiles; number: string }) {
  const { track, files } = row;
  const format = formatOf(files);
  const size = sizeOf(files);
  return (
    <li className="grid min-h-16 grid-cols-[24px_1fr] items-center gap-3 px-4 py-2.5">
      <span className="text-small text-muted-foreground tabular-nums">{number}</span>
      <div className="min-w-0">
        <div className="text-body-m font-medium break-words">{track.title}</div>
        <div className="text-small text-muted-foreground">
          <StatusChip variant="word" status={libraryChip(track.state)} />
          {track.duration_ms == null ? null : (
            <>
              {" · "}
              <span className="font-mono">{formatDuration(track.duration_ms)}</span>
            </>
          )}
          {format === null ? null : ` · ${format}`}
          {size === null ? null : (
            <>
              {" · "}
              <span className="font-mono">{size}</span>
            </>
          )}
        </div>
      </div>
    </li>
  );
}

interface TrackTableProps {
  detail: AlbumDetailView;
  rows: readonly TrackFiles[];
  multiDisc: boolean;
  folder: string | null;
  onFindReleases: () => void;
}

function useDeleteTrackFile(albumId: number) {
  const queryClient = useQueryClient();
  const { deleteFile, dialog } = useDeleteFile();
  const handleDelete = (file: TrackFileView) =>
    deleteFile({
      path: file.path,
      detail: `${file.track_number}. ${file.track_title} · ${formatBytes(file.size_bytes)}`,
      remove: (deleteFromDisk, blocklistRelease) =>
        api.deleteAlbumFile(albumId, file.id, file.path, deleteFromDisk, blocklistRelease),
      refresh: () => void invalidateLibrary(queryClient, "music"),
    });
  return { handleDelete, dialog };
}

function TrackTable({ detail, rows, multiDisc, folder, onFindReleases }: TrackTableProps) {
  const { handleDelete, dialog } = useDeleteTrackFile(detail.album.id);
  return (
    <div className={CARD_SURFACE}>
      <Table>
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            <TableHead className={cn(HEAD_CELL, "w-12")}>#</TableHead>
            <TableHead className={HEAD_CELL}>Title</TableHead>
            <TableHead className={cn(HEAD_CELL, "w-40")}>File</TableHead>
            <TableHead className={cn(HEAD_CELL, "w-24 text-right")}>Time</TableHead>
            <TableHead className={cn(HEAD_CELL, "w-24")}>Format</TableHead>
            <TableHead className={cn(HEAD_CELL, "w-28 text-right")}>Size</TableHead>
            <TableHead className={cn(HEAD_CELL, "w-14")}>
              <span className="sr-only">Actions</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {rows.map((row) => (
            <TrackRow
              key={row.track.id}
              row={row}
              number={trackNumber(row.track, multiDisc)}
              detail={detail}
              onFindReleases={onFindReleases}
              onDelete={(file) => void handleDelete(file)}
            />
          ))}
        </TableBody>
      </Table>
      {folder === null ? null : (
        <div className="flex h-12 items-center gap-3 border-t border-border px-4">
          <HardDrive className="size-4 shrink-0 text-muted-foreground" aria-hidden />
          <span className="truncate font-mono text-small text-muted-foreground" title={folder}>
            {folder}
          </span>
        </div>
      )}
      {dialog}
    </div>
  );
}

interface TrackRowProps {
  row: TrackFiles;
  number: string;
  detail: AlbumDetailView;
  onFindReleases: () => void;
  onDelete: (file: TrackFileView) => void;
}

function TrackRow({ row, number, detail, onFindReleases, onDelete }: TrackRowProps) {
  const { track, files } = row;
  const format = formatOf(files);
  const size = sizeOf(files);
  const none = <span className="text-muted-foreground">{NONE}</span>;
  return (
    <TableRow>
      <TableCell className={cn(TABLE_CELL, "text-muted-foreground tabular-nums")}>
        {number}
      </TableCell>
      <TableCell className={cn(TABLE_CELL, "font-medium whitespace-normal")}>
        {track.title}
      </TableCell>
      <TableCell className={TABLE_CELL}>
        <TrackStatusCell
          artistId={detail.artist_id}
          albumId={detail.album.id}
          editionJudgedAt={detail.album.edition_judged_at}
          track={track}
        />
      </TableCell>
      <TableCell className={cn(TABLE_CELL, "text-right font-mono tabular-nums")}>
        {track.duration_ms == null ? none : formatDuration(track.duration_ms)}
      </TableCell>
      <TableCell className={TABLE_CELL}>{format ?? none}</TableCell>
      <TableCell className={cn(TABLE_CELL, "text-right font-mono tabular-nums")}>
        {size ?? none}
      </TableCell>
      <TableCell className={cn(TABLE_CELL, "text-right")}>
        <TrackAction
          track={track}
          files={files}
          onFindReleases={onFindReleases}
          onDelete={onDelete}
        />
      </TableCell>
    </TableRow>
  );
}

interface TrackActionProps {
  track: TrackView;
  files: readonly TrackFileView[];
  onFindReleases: () => void;
  onDelete: (file: TrackFileView) => void;
}

// A missing track searches the album's releases (grabs are album-grain); a track
// with files offers to delete each.
function TrackAction({ track, files, onFindReleases, onDelete }: TrackActionProps) {
  if (track.state === "missing") {
    return (
      <Button
        variant="ghost"
        size="icon"
        className={ROW_ACTION}
        aria-label={`${FIND_RELEASES}: ${track.title}`}
        onClick={onFindReleases}
      >
        <FindReleasesIcon />
      </Button>
    );
  }
  if (files.length === 0) {
    return null;
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="icon"
          className={ROW_ACTION}
          aria-label={`Track actions: ${track.title}`}
        >
          <Ellipsis />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {files.map((file) => (
          <DropdownMenuItem key={file.id} variant="destructive" onSelect={() => onDelete(file)}>
            {files.length === 1 ? "Delete file" : `Delete ${fileName(file.path)}`}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
