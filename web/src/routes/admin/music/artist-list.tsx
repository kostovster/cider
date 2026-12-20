import { Fragment } from "react";
import { Link } from "react-router";
import { ChevronDown } from "lucide-react";

import type { ArtistView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { groupByLetter, type IndexLetter } from "@/lib/letters";
import { albumCountLabel } from "@/lib/musicMeta";
import { artistChip, type ChipStatus } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { cn } from "@/lib/utils";
import { XL_UP, type Layout } from "@/hooks/useLayout";
import { useMediaQuery } from "@/hooks/useMediaQuery";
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
import { artistThumb } from "@/routes/admin/music/music-list";

function monitoredAlbums(artist: ArtistView): string {
  return artist.monitored_album_count === 0
    ? "None"
    : `${formatCount(artist.monitored_album_count)} of ${formatCount(artist.album_count)}`;
}

// Beside Artist. Below `xl` Albums gives way; Monitored albums still reads "N of M".
const COLUMNS = [
  { label: "Status", className: "w-50" },
  { label: "Albums", className: "w-30 text-right" },
  { label: "Monitored albums", className: "w-40 text-right" },
] as const satisfies readonly { label: string; className: string }[];

// A `null` letter is one run of rows in the given order, with no letter row.
type Groups = readonly { letter: IndexLetter | null; items: readonly ArtistView[] }[];

function ArtistRow({
  artist,
  chip,
  wide,
}: {
  artist: ArtistView;
  chip: ChipStatus;
  wide: boolean;
}) {
  return (
    <TableRow className="relative">
      <TableCell className={TABLE_CELL}>
        <span className="flex min-w-0 items-center gap-3">
          <RowThumb thumb={artistThumb(artist)} />
          <Link to={titlePath("artist", artist.id)} className={ROW_LINK}>
            {artist.name}
          </Link>
        </span>
      </TableCell>
      <TableCell className={TABLE_CELL}>
        <StatusChip status={chip} />
      </TableCell>
      {wide ? (
        <TableCell className={cn(TABLE_CELL, "text-right tabular-nums")}>
          {formatCount(artist.album_count)}
        </TableCell>
      ) : null}
      <TableCell
        className={cn(
          TABLE_CELL,
          "text-right tabular-nums",
          artist.monitored_album_count === 0 && "text-muted-foreground",
        )}
      >
        {monitoredAlbums(artist)}
      </TableCell>
    </TableRow>
  );
}

function ArtistTable({
  groups,
  chip,
}: {
  groups: Groups;
  chip: (artist: ArtistView) => ChipStatus;
}) {
  const wide = useMediaQuery(XL_UP);
  const columns = wide ? COLUMNS : COLUMNS.filter((column) => column.label !== "Albums");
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
            {columns.map(({ label, className }) => (
              <TableHead key={label} className={cn(HEAD_CELL, className)}>
                {label}
              </TableHead>
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>
          {groups.map(({ letter, items }) => (
            <Fragment key={letter ?? ""}>
              {letter === null ? null : <LetterRow letter={letter} span={columns.length + 1} />}
              {items.map((artist) => (
                <ArtistRow key={artist.id} artist={artist} chip={chip(artist)} wide={wide} />
              ))}
            </Fragment>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

/**
 * The artists: a table from `lg`, else 64 px rows. `byLetter` files them under letter
 * group rows (letter headers with the A–Z strip on the phone); otherwise they keep
 * their order with no letters.
 */
export function ArtistList({
  artists,
  byLetter,
  layout,
  missingByArtist,
  progressByArtist,
}: {
  artists: readonly ArtistView[];
  byLetter: boolean;
  layout: Layout;
  missingByArtist: ReadonlyMap<number, number>;
  progressByArtist: ReadonlyMap<number, number>;
}) {
  const chip = (artist: ArtistView) =>
    artistChip(artist, {
      incomplete: missingByArtist.get(artist.id) ?? 0,
      progress: progressByArtist.get(artist.id) ?? null,
    });
  const renderRow = (artist: ArtistView) => (
    <ListRow
      key={artist.id}
      to={titlePath("artist", artist.id)}
      thumb={artistThumb(artist)}
      title={artist.name}
      meta={albumCountLabel(artist.album_count)}
      status={chip(artist)}
    />
  );

  if (layout === "desktop") {
    const groups: Groups = byLetter
      ? groupByLetter(artists, (a) => a.sort_name)
      : [{ letter: null, items: artists }];
    return <ArtistTable groups={groups} chip={chip} />;
  }
  if (!byLetter) {
    return (
      <ul aria-label="Artists" className="-mx-4 border-t border-border">
        {artists.map(renderRow)}
      </ul>
    );
  }
  return (
    <LetterSections
      label="Artists"
      groups={groupByLetter(artists, (a) => a.sort_name)}
      renderRow={renderRow}
    />
  );
}
