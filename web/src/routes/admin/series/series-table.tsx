import { Link } from "react-router";
import { ChevronDown } from "lucide-react";

import type { SeriesView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { episodesLabel } from "@/lib/seriesMeta";
import { seriesChip } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { HEAD_CELL, ROW_LINK, TABLE_CELL } from "@/components/blocks/library-list";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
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
import {
  episodesWithFiles,
  networkAndSeasons,
  nextAiringCell,
  nextAiringLine,
  noAiringWord,
  seriesThumb,
  type SeriesSort,
} from "@/routes/admin/series/series-list";

function SeriesRow({
  series,
  progress,
  now,
}: {
  series: SeriesView;
  progress: number | null;
  now: Date;
}) {
  return (
    <TableRow className="relative">
      <TableCell className={TABLE_CELL}>
        <span className="flex min-w-0 items-center gap-3">
          <RowThumb thumb={seriesThumb(series)} place="cell" />
          <span className="min-w-0">
            <Link to={titlePath("series", series.id)} className={cn(ROW_LINK, "block")}>
              {series.title}
            </Link>
            <span className="block truncate text-small text-muted-foreground">
              {networkAndSeasons(series)}
            </span>
          </span>
        </span>
      </TableCell>
      <TableCell className={TABLE_CELL}>
        <StatusChip status={seriesChip(series, { progress })} />
      </TableCell>
      <TableCell className={cn(TABLE_CELL, "tabular-nums")}>{episodesWithFiles(series)}</TableCell>
      <TableCell
        className={cn(
          TABLE_CELL,
          "tabular-nums",
          series.next_airing ? null : "text-muted-foreground",
        )}
      >
        {series.next_airing ? nextAiringCell(series.next_airing, now) : noAiringWord(series)}
      </TableCell>
    </TableRow>
  );
}

function SeriesTable({
  series,
  sort,
  progress,
  now,
}: {
  series: readonly SeriesView[];
  sort: SeriesSort;
  progress: ReadonlyMap<number, number>;
  now: Date;
}) {
  const sorted = (column: SeriesSort) =>
    sort === column ? <ChevronDown className="size-3.5" aria-hidden /> : null;
  return (
    <div className={CARD_SURFACE}>
      <Table className="table-fixed">
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            <TableHead className={HEAD_CELL}>
              <span className="inline-flex items-center gap-1">
                Series
                {sorted("title")}
              </span>
            </TableHead>
            <TableHead className={cn(HEAD_CELL, "w-44")}>Status</TableHead>
            <TableHead className={cn(HEAD_CELL, "w-38")}>Episodes with files</TableHead>
            <TableHead className={cn(HEAD_CELL, "w-55")}>
              <span className="inline-flex items-center gap-1">
                Next airing
                {sorted("next-airing")}
              </span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {series.map((row) => (
            <SeriesRow
              key={row.id}
              series={row}
              progress={progress.get(row.id) ?? null}
              now={now}
            />
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

function phoneLine(series: SeriesView, now: Date): string {
  if (series.next_airing) {
    return nextAiringLine(series.next_airing, now);
  }
  const episodes = `${formatCount(series.downloaded_episodes)} of ${episodesLabel(series.total_episodes)}`;
  return series.network ? `${series.network} · ${episodes}` : episodes;
}

/** The series: a table from `lg`, else 73 px rows; next airing leads each row. */
export function SeriesList({
  series,
  sort,
  layout,
  progress,
  now,
}: {
  series: readonly SeriesView[];
  sort: SeriesSort;
  layout: Layout;
  progress: ReadonlyMap<number, number>;
  now: Date;
}) {
  if (layout === "desktop") {
    return <SeriesTable series={series} sort={sort} progress={progress} now={now} />;
  }
  return (
    <ul aria-label="Series" className="-mx-4 border-t border-border">
      {series.map((row) => (
        <ListRow
          key={row.id}
          to={titlePath("series", row.id)}
          thumb={seriesThumb(row)}
          title={row.title}
          meta={phoneLine(row, now)}
          status={seriesChip(row, { progress: progress.get(row.id) ?? null })}
        />
      ))}
    </ul>
  );
}
