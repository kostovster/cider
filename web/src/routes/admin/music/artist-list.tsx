import { Fragment } from "react";
import { Link } from "react-router";
import { ChevronDown } from "lucide-react";

import type { ArtistView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { groupByLetter, type IndexLetter } from "@/lib/letters";
import { albumCountLabel } from "@/lib/musicMeta";
import type { ChipStatus } from "@/lib/status/chip";
import { artistChip, notMonitored } from "@/lib/status/library";
import { titlePath } from "@/lib/titlePath";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { LetterSections } from "@/components/blocks/az-index";
import { ListRow, RowLine, RowThumb, type LinePart } from "@/components/blocks/list-row";
import { StatusChip } from "@/components/primitives/status-chip";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { LetterRow } from "@/routes/admin/music/letter-row";
import { HEAD_CELL, ROW_LINK, TABLE_CELL } from "@/components/blocks/library-list";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { artistThumb, missingLine } from "@/routes/admin/music/music-list";

const COLUMN_COUNT = 3;

// A `null` letter is one run of rows in the given order, with no letter row.
type Groups = readonly { letter: IndexLetter | null; items: readonly ArtistView[] }[];

type Line = readonly (LinePart | null)[];

function inLibrary({ held_album_count: held, album_count: total }: ArtistView): string {
  return held === 0 ? "None" : `${formatCount(held)} of ${formatCount(total)}`;
}

function monitoredLine(artist: ArtistView): Line {
  return [notMonitored(artist)];
}

function heldLine(artist: ArtistView): Line {
  const held = artist.held_album_count;
  return [held === 0 ? "No albums" : albumCountLabel(held), notMonitored(artist)];
}

function ArtistRow({
  artist,
  chip,
  line,
}: {
  artist: ArtistView;
  chip: ChipStatus | null;
  line: Line;
}) {
  return (
    <TableRow className="relative">
      <TableCell className={TABLE_CELL}>
        <span className="flex min-w-0 items-center gap-3">
          <RowThumb thumb={artistThumb(artist)} />
          <span className="min-w-0">
            <Link to={titlePath("artist", artist.id)} className={cn(ROW_LINK, "block")}>
              {artist.name}
            </Link>
            <RowLine parts={line} />
          </span>
        </span>
      </TableCell>
      <TableCell className={TABLE_CELL}>{chip ? <StatusChip status={chip} /> : null}</TableCell>
      <TableCell
        className={cn(
          TABLE_CELL,
          "text-right tabular-nums",
          artist.held_album_count === 0 && "text-muted-foreground",
        )}
      >
        {inLibrary(artist)}
      </TableCell>
    </TableRow>
  );
}

function ArtistTable({
  groups,
  chip,
  line,
}: {
  groups: Groups;
  chip: (artist: ArtistView) => ChipStatus | null;
  line: (artist: ArtistView) => Line;
}) {
  return (
    <div className={CARD_SURFACE}>
      <Table className="table-fixed">
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            <TableHead className={HEAD_CELL}>
              <span className="inline-flex items-center gap-1">
                Artist
                <ChevronDown className="size-3.5" aria-hidden />
              </span>
            </TableHead>
            <TableHead className={cn(HEAD_CELL, "w-50")}>Status</TableHead>
            <TableHead className={cn(HEAD_CELL, "w-40 text-right")}>In library</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {groups.map(({ letter, items }) => (
            <Fragment key={letter ?? ""}>
              {letter === null ? null : <LetterRow letter={letter} span={COLUMN_COUNT} />}
              {items.map((artist) => (
                <ArtistRow
                  key={artist.id}
                  artist={artist}
                  chip={chip(artist)}
                  line={line(artist)}
                />
              ))}
            </Fragment>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

/**
 * The artists: a table from `lg`, else 64 px rows, filed under letter group rows (letter
 * headers with the A–Z strip on the phone). Under `missingLens` they keep their order with
 * no letters, each row naming the albums it misses.
 */
export function ArtistList({
  artists,
  missingLens,
  layout,
  progressByArtist,
}: {
  artists: readonly ArtistView[];
  missingLens: boolean;
  layout: Layout;
  progressByArtist: ReadonlyMap<number, number>;
}) {
  const chip = (artist: ArtistView) =>
    artistChip(artist, { progress: progressByArtist.get(artist.id) ?? null });
  const byLetter = () => groupByLetter(artists, (artist) => artist.name);
  const fullLine = layout === "desktop" ? monitoredLine : heldLine;
  const line = missingLens ? missingLine : fullLine;

  if (layout === "desktop") {
    return (
      <ArtistTable
        groups={missingLens ? [{ letter: null, items: artists }] : byLetter()}
        chip={chip}
        line={line}
      />
    );
  }
  const renderRow = (artist: ArtistView) => {
    const status = chip(artist);
    return (
      <ListRow
        key={artist.id}
        to={titlePath("artist", artist.id)}
        thumb={artistThumb(artist)}
        title={artist.name}
        line={line(artist)}
        {...(status ? { status } : {})}
      />
    );
  };
  if (missingLens) {
    return (
      <ul aria-label="Artists" className="-mx-[16px] border-t border-border">
        {artists.map(renderRow)}
      </ul>
    );
  }
  return <LetterSections label="Artists" groups={byLetter()} renderRow={renderRow} />;
}
