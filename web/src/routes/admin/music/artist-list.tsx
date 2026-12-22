import { Fragment } from "react";
import { Link } from "react-router";
import { ChevronDown } from "lucide-react";

import type { ArtistView } from "@/lib/api";
import { dotJoin, formatCount } from "@/lib/format";
import { groupByLetter, type IndexLetter } from "@/lib/letters";
import { albumCountLabel } from "@/lib/musicMeta";
import { artistChip, type ChipStatus } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { LetterSections } from "@/components/blocks/az-index";
import { ListRow, RowThumb } from "@/components/blocks/list-row";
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

const NOT_MONITORED = "Not monitored";
const COLUMN_COUNT = 3;

// A `null` letter is one run of rows in the given order, with no letter row.
type Groups = readonly { letter: IndexLetter | null; items: readonly ArtistView[] }[];

function ArtistRow({
  artist,
  chip,
  line,
}: {
  artist: ArtistView;
  chip: ChipStatus | null;
  line: string | null;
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
            {line === null ? null : (
              <span className="block truncate text-small text-muted-foreground">{line}</span>
            )}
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
        {artist.held_album_count === 0
          ? "None"
          : `${formatCount(artist.held_album_count)} of ${formatCount(artist.album_count)}`}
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
  line: (artist: ArtistView) => string | null;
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

  if (layout === "desktop") {
    return (
      <ArtistTable
        groups={missingLens ? [{ letter: null, items: artists }] : byLetter()}
        chip={chip}
        line={missingLens ? missingLine : (artist) => (artist.monitored ? null : NOT_MONITORED)}
      />
    );
  }
  const renderRow = (artist: ArtistView) => {
    const status = chip(artist);
    const held = artist.held_album_count;
    return (
      <ListRow
        key={artist.id}
        to={titlePath("artist", artist.id)}
        thumb={artistThumb(artist)}
        title={artist.name}
        meta={
          missingLens
            ? missingLine(artist)
            : dotJoin([
                held === 0 ? "No albums" : albumCountLabel(held),
                artist.monitored ? null : NOT_MONITORED,
              ])
        }
        {...(status ? { status } : {})}
      />
    );
  };
  if (missingLens) {
    return (
      <ul aria-label="Artists" className="-mx-4 border-t border-border">
        {artists.map(renderRow)}
      </ul>
    );
  }
  return <LetterSections label="Artists" groups={byLetter()} renderRow={renderRow} />;
}
