import { Fragment, type ReactNode } from "react";
import { Link } from "react-router";
import { ChevronDown, Search } from "lucide-react";

import type { MovieView } from "@/lib/api";
import {
  formatBytes,
  formatCount,
  formatDayMonth,
  formatNearTime,
  wholePercent,
} from "@/lib/format";
import { outcomeAt, qualityTierLabel, releaseDayLine, releaseLine } from "@/lib/movieMeta";
import { searchResultWord } from "@/lib/musicMeta";
import { libraryChip, releaseDayChip } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { cn, unreachable } from "@/lib/utils";
import { XL_UP, type Layout } from "@/hooks/useLayout";
import { useMediaQuery } from "@/hooks/useMediaQuery";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import { ListRow, RowThumb } from "@/components/blocks/list-row";
import { GROUP_CELL, HEAD_CELL, ROW_LINK, TABLE_CELL } from "@/components/blocks/library-list";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import type { Thumb } from "@/components/primitives/artwork";
import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { groupMissing, type MovieSort } from "@/routes/admin/movies/movie-list";

type Progress = ReadonlyMap<number, number>;

function movieThumb(movie: MovieView): Thumb {
  return { shape: "poster", src: movie.poster_url ?? null, alt: "", fallback: "film" };
}

function lastSearch(movie: MovieView): string {
  if (movie.last_outcome === null) {
    return "Not searched yet";
  }
  const word = searchResultWord(movie.last_outcome.result.reason);
  return `${word} ${formatNearTime(outcomeAt(movie.last_outcome, movie.last_search_at))}`;
}

function percent(progress: number | undefined): string {
  return progress === undefined ? "" : ` ${wholePercent(progress)}%`;
}

function fileLine(movie: MovieView, progress: number | undefined): string {
  switch (movie.state) {
    case "available":
      return movie.quality ? qualityTierLabel(movie.quality) : "Quality unknown";
    case "upcoming":
      return movie.release_gate ? releaseDayLine(movie.release_gate) : "Not out yet";
    case "missing":
      return lastSearch(movie);
    case "downloading":
      return `Downloading${percent(progress)}`;
    default:
      return unreachable(movie.state, `Unhandled library state: ${String(movie.state)}`);
  }
}

function yearLine(movie: MovieView, ...rest: ReactNode[]): ReactNode {
  const parts = [movie.year ?? null, ...rest].filter((part) => part !== null && part !== "");
  return parts.map((part, i) => (
    <Fragment key={i}>
      {i === 0 ? null : " · "}
      {part}
    </Fragment>
  ));
}

function TitleCell({ movie }: { movie: MovieView }) {
  return (
    <TableCell className={TABLE_CELL}>
      <span className="flex min-w-0 items-center gap-3">
        <RowThumb thumb={movieThumb(movie)} place="cell" />
        <span className="min-w-0">
          <Link to={titlePath("movie", movie.id)} className={cn(ROW_LINK, "block")}>
            {movie.title}
          </Link>
          <span className="block truncate text-small text-muted-foreground">
            {yearLine(movie, movie.monitored ? null : "Not monitored")}
          </span>
        </span>
      </span>
    </TableCell>
  );
}

function DesktopRow({
  movie,
  progress,
  added,
}: {
  movie: MovieView;
  progress: number | undefined;
  added: boolean;
}) {
  const filed = movie.size_bytes != null && movie.size_bytes > 0;
  return (
    <TableRow className="relative">
      <TitleCell movie={movie} />
      <TableCell className={TABLE_CELL}>
        <StatusChip status={libraryChip(movie.state, { progress: progress ?? null })} />
      </TableCell>
      <TableCell
        className={cn(
          TABLE_CELL,
          "truncate",
          movie.state !== "available" && "text-muted-foreground",
        )}
      >
        {fileLine(movie, progress)}
      </TableCell>
      <TableCell
        className={cn(
          TABLE_CELL,
          "text-right tabular-nums",
          filed ? "font-mono" : "text-muted-foreground",
        )}
      >
        {filed ? formatBytes(movie.size_bytes ?? 0) : "None"}
      </TableCell>
      {added ? (
        <TableCell className={cn(TABLE_CELL, "text-right text-muted-foreground tabular-nums")}>
          {formatDayMonth(movie.added_at)}
        </TableCell>
      ) : null}
    </TableRow>
  );
}

function TableGroup({
  title,
  movies,
  span,
  row,
}: {
  title: string;
  movies: readonly MovieView[];
  span: number;
  row: (movie: MovieView) => ReactNode;
}) {
  if (movies.length === 0) {
    return null;
  }
  return (
    <>
      <TableRow className="hover:bg-transparent">
        <TableCell colSpan={span} className={GROUP_CELL}>
          <span className="flex justify-between">
            {title}
            <span className="tabular-nums">{formatCount(movies.length)}</span>
          </span>
        </TableCell>
      </TableRow>
      {movies.map(row)}
    </>
  );
}

const COLUMNS = [
  { label: "Movie" },
  { label: "Status", className: "w-36 xl:w-44" },
  { label: "File", className: "w-48 xl:w-55" },
  { label: "Size", className: "w-24 text-right xl:w-26 [&>span]:justify-end" },
  { label: "Added", className: "w-26 text-right [&>span]:justify-end" },
] as const satisfies readonly { label: string; className?: string }[];

function useColumns() {
  const added = useMediaQuery(XL_UP);
  return { added, columns: added ? COLUMNS : COLUMNS.filter((column) => column.label !== "Added") };
}

const SORTED_COLUMN: Readonly<Record<MovieSort, string>> = {
  added: "Added",
  title: "Movie",
  year: "Movie",
  size: "Size",
  imported: "File",
};

function Head({ label, sort, className }: { label: string; sort: MovieSort; className?: string }) {
  return (
    <TableHead className={cn(HEAD_CELL, className)}>
      <span className="inline-flex items-center gap-1">
        {label}
        {SORTED_COLUMN[sort] === label ? <ChevronDown className="size-3.5" aria-hidden /> : null}
      </span>
    </TableHead>
  );
}

function MovieTable({
  movies,
  sort,
  grouped,
  progress,
}: {
  movies: readonly MovieView[];
  sort: MovieSort;
  grouped: boolean;
  progress: Progress;
}) {
  const { added, columns } = useColumns();
  const span = columns.length;
  const row = (movie: MovieView) => (
    <DesktopRow key={movie.id} movie={movie} progress={progress.get(movie.id)} added={added} />
  );
  const groups = grouped ? groupMissing(movies) : null;
  return (
    <div className={CARD_SURFACE}>
      <Table className="table-fixed">
        <TableHeader>
          <TableRow className="hover:bg-transparent">
            {columns.map((column) => (
              <Head key={column.label} {...column} sort={sort} />
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>
          {groups === null ? (
            movies.map(row)
          ) : (
            <>
              <TableGroup title="Nothing found" movies={groups.searched} span={span} row={row} />
              <TableGroup title="Not out yet" movies={groups.notOut} span={span} row={row} />
            </>
          )}
        </TableBody>
      </Table>
    </div>
  );
}

function nextSearch(movie: MovieView): string {
  if (movie.next_search_at === null) {
    return lastSearch(movie);
  }
  const at = formatNearTime(movie.next_search_at);
  return movie.search_tier === "daily" ? `Searched daily · next ${at}` : `Next search ${at}`;
}

function MissingRow({ movie }: { movie: MovieView }) {
  const search = useSearchMissing({ kind: "movie", id: movie.id });
  return (
    <ListRow
      to={titlePath("movie", movie.id)}
      thumb={movieThumb(movie)}
      title={movie.title}
      meta={yearLine(
        movie,
        <StatusChip key="state" status={libraryChip("missing")} variant="word" />,
        nextSearch(movie),
      )}
      action={{
        label: "Search",
        icon: Search,
        onSelect: () => search.mutate(),
        busy: search.isPending,
      }}
      error={search.isError ? <RowError error={search.error} fallback={SEARCH_FAILED} /> : null}
    />
  );
}

function PhoneRow({ movie, progress }: { movie: MovieView; progress: number | undefined }) {
  if (movie.state === "missing" && movie.monitored) {
    return <MissingRow movie={movie} />;
  }
  const gate = movie.state === "upcoming" ? movie.release_gate : null;
  const detail = gate
    ? releaseLine(gate)
    : movie.state === "available"
      ? fileLine(movie, progress)
      : null;
  return (
    <ListRow
      to={titlePath("movie", movie.id)}
      thumb={movieThumb(movie)}
      title={movie.title}
      meta={yearLine(movie, detail, movie.monitored ? null : "Not monitored")}
      status={
        gate ? releaseDayChip(gate) : libraryChip(movie.state, { progress: progress ?? null })
      }
    />
  );
}

function PhoneGroup({
  title,
  movies,
  progress,
}: {
  title: string;
  movies: readonly MovieView[];
  progress: Progress;
}) {
  if (movies.length === 0) {
    return null;
  }
  return (
    <section aria-label={title}>
      <h2 className="flex h-9 items-center justify-between border-b border-border px-4 text-small font-semibold text-muted-foreground">
        {title}
        <span className="tabular-nums">{formatCount(movies.length)}</span>
      </h2>
      <ul>
        {movies.map((movie) => (
          <PhoneRow key={movie.id} movie={movie} progress={progress.get(movie.id)} />
        ))}
      </ul>
    </section>
  );
}

/**
 * The movies: a table from `lg` (Movie, Status, File, Size, Added), else 72 px rows;
 * the Missing lens groups them as Nothing found and Not out yet, a missing row with
 * its next search and a Search.
 */
export function MovieList({
  movies,
  sort,
  layout,
  grouped,
  progress,
}: {
  movies: readonly MovieView[];
  sort: MovieSort;
  layout: Layout;
  grouped: boolean;
  progress: Progress;
}) {
  if (layout === "desktop") {
    return <MovieTable movies={movies} sort={sort} grouped={grouped} progress={progress} />;
  }
  if (grouped) {
    const groups = groupMissing(movies);
    return (
      <div className="-mx-4">
        <PhoneGroup title="Nothing found" movies={groups.searched} progress={progress} />
        <PhoneGroup title="Not out yet" movies={groups.notOut} progress={progress} />
      </div>
    );
  }
  return (
    <ul className="-mx-4">
      {movies.map((movie) => (
        <PhoneRow key={movie.id} movie={movie} progress={progress.get(movie.id)} />
      ))}
    </ul>
  );
}
