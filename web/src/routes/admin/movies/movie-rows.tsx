import type { ReactNode } from "react";
import { Link } from "react-router";
import { ChevronDown, Search } from "lucide-react";

import type { MovieView } from "@/lib/api";
import {
  dotJoin,
  formatBytes,
  formatCount,
  formatDayMonth,
  formatNearTime,
  upperFirst,
  wholePercent,
} from "@/lib/format";
import {
  nextSearchWords,
  outcomeAt,
  qualityTierLabel,
  releaseDayLine,
  releaseLine,
} from "@/lib/movieMeta";
import { searchResultWord } from "@/lib/musicMeta";
import { movieChip, notMonitored, releaseDayChip } from "@/lib/status/library";
import { titlePath } from "@/lib/titlePath";
import { cn, unreachable } from "@/lib/utils";
import { XL_UP, type Layout } from "@/hooks/useLayout";
import { useMediaQuery } from "@/hooks/useMediaQuery";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import { ListRow, RowLine, RowThumb } from "@/components/blocks/list-row";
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
    return movie.last_search_at
      ? `Searched ${formatNearTime(movie.last_search_at)}`
      : "Not searched yet";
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
      return movie.only_in_cinemas_since === null
        ? lastSearch(movie)
        : `Since ${formatDayMonth(movie.only_in_cinemas_since)}`;
    case "downloading":
      return `Downloading${percent(progress)}`;
    default:
      return unreachable(movie.state, `Unhandled library state: ${String(movie.state)}`);
  }
}

function yearOf(movie: MovieView): string | null {
  return movie.year ? String(movie.year) : null;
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
          <RowLine parts={[yearOf(movie), notMonitored(movie)]} />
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
        <StatusChip status={movieChip(movie, { progress: progress ?? null })} />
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
          {grouped
            ? groupMissing(movies).map((group) => (
                <TableGroup key={group.title} {...group} span={span} row={row} />
              ))
            : movies.map(row)}
        </TableBody>
      </Table>
    </div>
  );
}

function nextSearch(movie: MovieView): string {
  if (movie.next_search_at === null) {
    return lastSearch(movie);
  }
  return movie.search_tier === "daily"
    ? `Searched daily · ${nextSearchWords(movie.next_search_at, { lead: "next" })}`
    : upperFirst(nextSearchWords(movie.next_search_at));
}

function MissingRow({ movie, grouped }: { movie: MovieView; grouped: boolean }) {
  const search = useSearchMissing({
    kind: "movie",
    id: movie.id,
    title: movie.title,
    seeks: "file",
  });
  return (
    <ListRow
      to={titlePath("movie", movie.id)}
      thumb={movieThumb(movie)}
      title={movie.title}
      line={[{ cut: nextSearch(movie) }]}
      {...(grouped ? {} : { status: movieChip(movie) })}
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

function CinemaRow({ movie, since }: { movie: MovieView; since: string }) {
  return (
    <ListRow
      to={titlePath("movie", movie.id)}
      thumb={movieThumb(movie)}
      title={movie.title}
      line={[
        { status: movieChip(movie), more: `since ${formatDayMonth(since)}` },
        notMonitored(movie),
      ]}
    />
  );
}

// Under a heading of the Missing lens, which names their state, missing rows leave it out.
function PhoneRow({
  movie,
  progress,
  grouped,
}: {
  movie: MovieView;
  progress: number | undefined;
  grouped: boolean;
}) {
  if (movie.only_in_cinemas_since !== null) {
    return <CinemaRow movie={movie} since={movie.only_in_cinemas_since} />;
  }
  if (movie.state === "missing" && movie.monitored) {
    return <MissingRow movie={movie} grouped={grouped} />;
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
      line={[{ cut: dotJoin([yearOf(movie), detail]) }, notMonitored(movie)]}
      status={gate ? releaseDayChip(gate) : movieChip(movie, { progress: progress ?? null })}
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
          <PhoneRow key={movie.id} movie={movie} progress={progress.get(movie.id)} grouped />
        ))}
      </ul>
    </section>
  );
}

/**
 * The movies: a table from `lg` (Movie, Status, File, Size, Added), else 72 px rows;
 * the Missing lens groups them as Nothing found, Waiting for a home release and Not out
 * yet, a row of the first with its next search and a Search.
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
    return (
      <div className="-mx-[16px]">
        {groupMissing(movies).map((group) => (
          <PhoneGroup key={group.title} {...group} progress={progress} />
        ))}
      </div>
    );
  }
  return (
    <ul className="-mx-[16px]">
      {movies.map((movie) => (
        <PhoneRow key={movie.id} movie={movie} progress={progress.get(movie.id)} grouped={false} />
      ))}
    </ul>
  );
}
