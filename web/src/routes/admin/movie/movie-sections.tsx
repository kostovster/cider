import { Fragment, useState, type ReactNode } from "react";
import { Link } from "react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Ban, ChevronRight, FileVideo, Trash2 } from "lucide-react";
import { toast } from "sonner";

import {
  api,
  type AcquisitionStatusView,
  type BlocklistedReleaseView,
  type MovieFileView,
  type MovieView,
  type QualityProfileView,
} from "@/lib/api";
import { failureLabel } from "@/lib/failure-reasons";
import { dotJoin, fileName, formatBytes, formatCountOf, formatDayMonth } from "@/lib/format";
import { profileWantsValue, qualityTierLabel } from "@/lib/movieMeta";
import { queryKeys } from "@/lib/queryKeys";
import { cn } from "@/lib/utils";
import { invalidateLibrary } from "@/lib/ws";
import { useDeleteFile } from "@/hooks/useDeleteFile";
import { SectionHeading } from "@/components/blocks/detail-header";
import { QueryBand } from "@/components/blocks/query-band";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { BLOCKLIST_PATH } from "@/routes/admin/settings/sections";

const CARD = "rounded-lg border border-border bg-card shadow-card";
const ROW_BUTTON = "h-11 px-4 text-body-m lg:h-9 lg:px-3.5 lg:text-body";
const ICON_BUTTON = "size-11 lg:size-9";

// A break after each dot or underscore, so a release name wraps between its parts.
function ReleaseName({ name }: { name: string }) {
  return name.split(/(?<=[._])/).map((part, i) => (
    <Fragment key={i}>
      {i === 0 ? null : <wbr />}
      {part}
    </Fragment>
  ));
}

function FileRow({
  file,
  divider,
  onDelete,
}: {
  file: MovieFileView;
  divider: boolean;
  onDelete: () => void;
}) {
  const name = fileName(file.path);
  return (
    <li
      className={cn("flex items-center gap-3 py-2 pr-2 pl-4", divider && "border-b border-border")}
    >
      <FileVideo className="size-4 shrink-0 text-muted-foreground" aria-hidden />
      <div className="min-w-0 flex-1">
        <p className="truncate font-mono text-small" title={file.path}>
          {name}
        </p>
        <p className="text-small text-muted-foreground">
          {qualityTierLabel(file.quality)} · {formatBytes(file.size_bytes)} · imported{" "}
          {formatDayMonth(file.added_at)}
        </p>
      </div>
      <Button
        variant="ghost"
        size="icon"
        className={ICON_BUTTON}
        aria-label={`Delete ${name}`}
        onClick={onDelete}
      >
        <Trash2 />
      </Button>
    </li>
  );
}

function NoFile({ upcoming }: { upcoming: boolean }) {
  return (
    <p
      className={cn(
        CARD,
        "flex min-h-12.5 items-center gap-3 px-4 py-3 text-body-m text-muted-foreground lg:text-body",
      )}
    >
      <FileVideo className="size-4 shrink-0" aria-hidden />
      {upcoming ? "No file yet" : "No file"}
    </p>
  );
}

function FileList({
  rows,
  onDelete,
}: {
  rows: readonly MovieFileView[];
  onDelete: (file: MovieFileView) => Promise<void>;
}) {
  return (
    <ul className={CARD}>
      {rows.map((file, i) => (
        <FileRow
          key={file.id}
          file={file}
          divider={i < rows.length - 1}
          // deleteFile settles its own failures in the delete dialog.
          onDelete={() => void onDelete(file)}
        />
      ))}
    </ul>
  );
}

/** The movie's file: its name, quality, size and import day with Delete, or "No file". */
export function FileBand({ movie }: { movie: MovieView }) {
  const queryClient = useQueryClient();
  const { deleteFile, dialog } = useDeleteFile();
  const files = useQuery({
    queryKey: queryKeys.movieFiles(movie.id),
    queryFn: ({ signal }) => api.listMovieFiles(movie.id, signal),
    enabled: movie.last_imported_at != null,
  });
  if (movie.last_imported_at == null) {
    return <NoFile upcoming={movie.state === "upcoming"} />;
  }
  const refresh = () => void invalidateLibrary(queryClient, "movies");
  const handleDelete = (file: MovieFileView) =>
    deleteFile({
      path: file.path,
      detail: `${qualityTierLabel(file.quality)} · ${formatBytes(file.size_bytes)}`,
      anotherCopy: { missingTracks: 0 },
      remove: (purpose) => api.deleteMovieFile(movie.id, file, purpose),
      refresh,
    });
  return (
    <QueryBand
      query={files}
      loading={<Skeleton className="h-14 rounded-lg" />}
      fallbackMessage="Couldn't read the movie's files."
    >
      {(rows) =>
        rows.length === 0 ? (
          <NoFile upcoming={false} />
        ) : (
          <>
            <FileList rows={rows} onDelete={handleDelete} />
            {dialog}
          </>
        )
      }
    </QueryBand>
  );
}

function BlocklistedRow({
  movieId,
  release,
  divider,
}: {
  movieId: number;
  release: BlocklistedReleaseView;
  divider: boolean;
}) {
  const queryClient = useQueryClient();
  const title = release.release_title ?? "Release with no recorded title";
  const unblock = useMutation({
    mutationFn: () => api.deleteBlocklist(release.release_id),
    onSuccess: () => {
      toast.success(`Unblocked ${title}`);
      // invalidateQueries never rejects; a failed re-read shows in that query's error state.
      void queryClient.invalidateQueries({ queryKey: queryKeys.movie(movieId) });
      void queryClient.invalidateQueries({ queryKey: queryKeys.blocklist() });
    },
  });
  const why = dotJoin([failureLabel(release.reason), release.indexer]);
  return (
    <li
      className={cn(
        "flex flex-wrap items-start gap-3 px-4 py-3",
        divider && "border-b border-border",
      )}
    >
      <Ban className="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-hidden />
      {/* Enlarged text leaves the name no room beside the button, which then takes a line. */}
      <div className="min-w-0 flex-1 basis-[min(10rem,60%)]">
        <p className="font-mono text-small wrap-anywhere">
          {release.release_title === null ? title : <ReleaseName name={release.release_title} />}
        </p>
        <p className="text-small text-muted-foreground">{why}</p>
        {unblock.isError ? (
          <RowError error={unblock.error} fallback="Couldn't unblock this release." />
        ) : null}
      </div>
      <Button
        variant="outline"
        className={ROW_BUTTON}
        aria-label={`Unblock ${title}`}
        disabled={unblock.isPending}
        onClick={() => unblock.mutate()}
      >
        Unblock
      </Button>
    </li>
  );
}

function MoreBlocklisted({ more }: { more: number }) {
  if (more <= 0) {
    return null;
  }
  return (
    <li className="px-4 text-small lg:py-3">
      <Link
        to={BLOCKLIST_PATH}
        className="inline-flex min-h-11 items-center font-medium text-link lg:min-h-0"
      >
        {more} more on the blocklist
      </Link>
    </li>
  );
}

/** The releases cider will not grab again for the movie, each with Unblock; absent when none. */
export function BlocklistedBand({
  movieId,
  status,
}: {
  movieId: number;
  status: AcquisitionStatusView;
}) {
  if (status.blocklisted.length === 0) {
    return null;
  }
  const more = status.blocklisted_total - status.blocklisted.length;
  return (
    <>
      <div className="flex flex-wrap items-baseline justify-between gap-x-4">
        <SectionHeading title="Blocklisted" count={status.blocklisted_total} spacing="video" />
        <Link
          to={BLOCKLIST_PATH}
          className="inline-flex min-h-11 items-center text-small font-medium text-link lg:min-h-0"
        >
          Open blocklist
        </Link>
      </div>
      <ul className={CARD}>
        {status.blocklisted.map((release, i) => (
          <BlocklistedRow
            key={release.id}
            movieId={movieId}
            release={release}
            divider={i < status.blocklisted.length - 1 || more > 0}
          />
        ))}
        <MoreBlocklisted more={more} />
      </ul>
    </>
  );
}

/** How many releases are blocked for a movie that has its file: one link to them in the blocklist. */
export function BlockedReleasesRow({ movie, blocked }: { movie: MovieView; blocked: number }) {
  if (blocked === 0) {
    return null;
  }
  return (
    <Link
      to={{ pathname: BLOCKLIST_PATH, search: `?${new URLSearchParams({ q: movie.title })}` }}
      className={cn(
        CARD,
        "mt-2 flex min-h-11 items-center gap-3 px-4 py-2 text-body-m text-muted-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring lg:text-body",
      )}
    >
      <span className="flex-1">
        {formatCountOf(blocked, { one: "release", many: "releases" })} blocked
      </span>
      <ChevronRight className="size-4 shrink-0" aria-hidden />
    </Link>
  );
}

function Fact({
  label,
  children,
  muted = false,
}: {
  label: string;
  children: ReactNode;
  muted?: boolean;
}) {
  return (
    <div className="flex min-h-11 items-center justify-between gap-4 border-b border-border px-4 text-body-m last:border-b-0 lg:text-body">
      <dt>{label}</dt>
      <dd className={cn("min-w-0 truncate text-right", muted && "text-muted-foreground")}>
        {children}
      </dd>
    </div>
  );
}

type ReleaseRow = "cinema" | "digital" | "physical";

const AWAITED_ROWS: Readonly<
  Record<NonNullable<NonNullable<MovieView["release_gate"]>["release"]>, readonly ReleaseRow[]>
> = {
  cinema: ["cinema"],
  digital: ["digital"],
  physical: ["physical"],
  digital_and_physical: ["digital", "physical"],
};

/** The movie's three release dates; while its search waits, the awaited one stands out. */
export function ReleaseDates({ movie }: { movie: MovieView }) {
  const awaited = movie.release_gate?.release;
  const marked: readonly ReleaseRow[] = awaited ? AWAITED_ROWS[awaited] : [];
  const row = (key: ReleaseRow, label: string, at: string | null | undefined) => (
    <Fact label={label} muted={marked.length > 0 && !marked.includes(key)}>
      {at ? formatDayMonth(at) : "Not known"}
    </Fact>
  );
  return (
    <dl className={CARD}>
      {row("cinema", "In cinemas", movie.in_cinemas_at)}
      {row("digital", "Digital", movie.digital_release_at)}
      {row("physical", "Physical", movie.physical_release_at)}
    </dl>
  );
}

function ExternalLinks({ movie }: { movie: MovieView }) {
  const link = "font-medium text-link underline-offset-2 hover:underline";
  return (
    <>
      <a
        href={`https://www.themoviedb.org/movie/${movie.tmdb_id}`}
        target="_blank"
        rel="noreferrer"
        className={link}
      >
        TMDB
      </a>
      {movie.imdb_id ? (
        <>
          {" · "}
          <a
            href={`https://www.imdb.com/title/${movie.imdb_id}`}
            target="_blank"
            rel="noreferrer"
            className={link}
          >
            IMDb
          </a>
        </>
      ) : null}
    </>
  );
}

const NOT_FOUND = "Not found";

/** What cider wants for the movie and where it keeps it: profile, folder, added day, links. */
export function Details({
  movie,
  profile,
  folder,
}: {
  movie: MovieView;
  profile: QualityProfileView | undefined;
  folder: string | undefined;
}) {
  return (
    <dl className={CARD}>
      <Fact label="Quality profile">{profile?.name ?? NOT_FOUND}</Fact>
      <Fact label="Wants">{profile ? profileWantsValue(profile) : NOT_FOUND}</Fact>
      <Fact label="Folder" muted>
        <span className="font-mono text-small">{folder ?? NOT_FOUND}</span>
      </Fact>
      <Fact label="Added">{formatDayMonth(movie.added_at)}</Fact>
      <Fact label="Links">
        <ExternalLinks movie={movie} />
      </Fact>
    </dl>
  );
}

/** The synopsis, three lines until More opens it. */
export function About({ overview }: { overview: string }) {
  const [open, setOpen] = useState(false);
  return (
    <div>
      <p className={cn("text-body-m lg:text-body", !open && "line-clamp-3")}>{overview}</p>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((was) => !was)}
        className="-mt-2 inline-flex min-h-11 min-w-11 items-center text-small font-medium text-link lg:mt-1 lg:min-h-0 lg:min-w-0 lg:text-body"
      >
        {open ? "Less" : "More"}
      </button>
    </div>
  );
}
