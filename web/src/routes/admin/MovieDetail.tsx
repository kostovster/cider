import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ArrowUp,
  CircleCheck,
  CircleX,
  Download,
  Ellipsis,
  Eye,
  EyeOff,
  Film,
  History as HistoryIcon,
  Pencil,
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import { toast } from "sonner";

import {
  api,
  type AcquisitionStatusView,
  type MovieHistoryView,
  type MovieView,
  type QualityProfileView,
} from "@/lib/api";
import { failureLabel } from "@/lib/failure-reasons";
import { FIND_RELEASES, FindReleasesIcon } from "@/lib/findReleases";
import { dotJoin, fileName } from "@/lib/format";
import { runtimeLabel, searchStartsNote } from "@/lib/movieMeta";
import { queries } from "@/lib/queries";
import { downloadProgressByMovie } from "@/lib/queueProgress";
import { queryKeys } from "@/lib/queryKeys";
import { movieReleasesSubject, pickReplaces } from "@/lib/releaseHeading";
import { invalidateLibrary } from "@/lib/ws";
import { useLayout } from "@/hooks/useLayout";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { usePlexLink } from "@/hooks/usePlexLink";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import {
  ActionAlerts,
  DetailHeader,
  DetailRoute,
  FindReleasesButton,
  HEADER_ICON,
  PHONE_HEADER_ICON,
  PrimaryAction,
  SectionHeading,
} from "@/components/blocks/detail-header";
import { HistoryFeed, type HistoryEntry } from "@/components/blocks/history-feed";
import { MovieEditDialog } from "@/components/blocks/movie-edit-dialog";
import { PlexHeaderButton } from "@/components/blocks/plex-button";
import { QueryBand, type BandQuery } from "@/components/blocks/query-band";
import { ReleasePickerDialog } from "@/components/blocks/release-picker";
import { ContentContainer } from "@/components/primitives/content-container";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";
import { useQueueContext } from "@/routes/admin/queueSocket";
import {
  About,
  BlockedReleasesRow,
  BlocklistedBand,
  Details,
  FileBand,
  ReleaseDates,
} from "@/routes/admin/movie/movie-sections";
import { movieSentence } from "@/routes/admin/movie/movie-state";

/** The movie page (`/admin/movies/:id`): what holds for it, its file, blocklist, history and facts. */
export function MovieDetail() {
  return (
    <DetailRoute
      read={(id) => ({
        queryKey: queryKeys.movie(id),
        queryFn: ({ signal }) => api.getMovie(id, signal),
      })}
      shape="poster"
      noun="movie"
      icon={Film}
      back={{ label: "Back to movies", to: "/admin/movies" }}
    >
      {(movie, id) => <MoviePage key={id} movie={movie} />}
    </DetailRoute>
  );
}

interface MovieFacts {
  readonly profile: QualityProfileView | undefined;
  readonly folder: string | undefined;
}

function useMovieFacts(movie: MovieView) {
  const profiles = useQuery(queries.qualityProfiles());
  const roots = useQuery(queries.rootFolders());
  const settings = useQuery({
    ...queries.webhooksSettings(),
    enabled: movie.release_gate !== null && movie.monitored,
  });
  const profile = profiles.data?.find((p) => p.id === movie.quality_profile_id);
  const details: BandQuery<MovieFacts> = {
    data:
      profiles.data && roots.data
        ? { profile, folder: roots.data.find((root) => root.id === movie.root_folder_id)?.path }
        : undefined,
    isPending: profiles.isPending || roots.isPending,
    error: profiles.error ?? roots.error,
    refetch: () => Promise.all([profiles.refetch(), roots.refetch()]),
  };
  return { profileName: profile?.name, details, settings };
}

type MovieFactReads = ReturnType<typeof useMovieFacts>;

function DetailsBand({ movie, facts }: { movie: MovieView; facts: BandQuery<MovieFacts> }) {
  return (
    <QueryBand
      query={facts}
      loading={<Skeleton className="h-56 rounded-lg" />}
      fallbackMessage="Couldn't read the movie's quality profile and folder."
    >
      {({ profile, folder }) => <Details movie={movie} profile={profile} folder={folder} />}
    </QueryBand>
  );
}

function MovieMeta({ movie, profile }: { movie: MovieView; profile: string | undefined }) {
  const phone = useLayout() === "phone";
  const middle = phone
    ? movie.runtime_minutes
      ? runtimeLabel(movie.runtime_minutes)
      : null
    : (movie.genres[0] ?? null);
  return dotJoin([movie.year, middle, profile]);
}

function MoviePage({ movie }: { movie: MovieView }) {
  const acquisition = useQuery({
    queryKey: queryKeys.movieAcquisition(movie.id),
    queryFn: ({ signal }) => api.movieAcquisition(movie.id, signal),
  });
  const facts = useMovieFacts(movie);
  const actions = useMovieActions(movie);
  return (
    <ContentContainer>
      <MovieHeader movie={movie} acquisition={acquisition.data} facts={facts} actions={actions} />
      <MovieSections movie={movie} acquisition={acquisition} details={facts.details} />
      {actions.dialogs}
    </ContentContainer>
  );
}

function MovieHeader({
  movie,
  acquisition,
  facts,
  actions,
}: {
  movie: MovieView;
  acquisition: AcquisitionStatusView | undefined;
  facts: MovieFactReads;
  actions: MovieActions;
}) {
  const { items } = useQueueContext();
  const progress = downloadProgressByMovie(items ?? []).get(movie.id);
  const history = useMovieHistory(movie.id);
  const lostFile = history.data?.some((row) => row.event === "deleted") ?? false;
  const state = movieSentence({ movie, acquisition, progress, lostFile });
  const gate = movie.release_gate;
  const cadenceSecs = facts.settings.data?.rss_min_recheck_secs;
  return (
    <>
      <DetailHeader
        art={{ shape: "poster", src: movie.poster_url ?? null, alt: "", fallback: "film" }}
        title={movie.title}
        meta={<MovieMeta movie={movie} profile={facts.profileName} />}
        state={{
          sentence: <span className="font-medium">{state.sentence}</span>,
          phone: <span className="text-body-m font-medium">{state.sentence}</span>,
          detail: state.detail,
        }}
        actions={<MovieActionRow actions={actions} phone={false} />}
        phoneActions={<MovieActionRow actions={actions} phone />}
        note={
          gate === null ? null : searchStartsNote(gate, { monitored: movie.monitored, cadenceSecs })
        }
        back={{ label: "Movies", to: "/admin/movies" }}
        phoneTitle="section"
        spacing="video"
      />
      <MovieAlerts actions={actions} />
      <QueryBand query={facts.settings} fallbackMessage="Couldn't read how often cider searches.">
        {() => null}
      </QueryBand>
    </>
  );
}

function MovieSections({
  movie,
  acquisition,
  details,
}: {
  movie: MovieView;
  acquisition: BandQuery<AcquisitionStatusView>;
  details: BandQuery<MovieFacts>;
}) {
  const phone = useLayout() === "phone";
  const held = movie.last_imported_at != null;
  const facets = (
    <>
      <SectionHeading title="Release dates" spacing="video" />
      <ReleaseDates movie={movie} />
      <SectionHeading title="Details" spacing="video" />
      <DetailsBand movie={movie} facts={details} />
    </>
  );
  return (
    <div className="lg:mt-2 lg:grid lg:grid-cols-[minmax(0,1fr)_22.75rem] lg:gap-x-6">
      <div className="min-w-0">
        <SectionHeading title="File" spacing="video" />
        <FileBand movie={movie} />
        <QueryBand query={acquisition} fallbackMessage="Couldn't read what holds the movie back.">
          {(status) => (held ? null : <BlocklistedBand movieId={movie.id} status={status} />)}
        </QueryBand>
        {phone ? facets : null}
        <SectionHeading title="History" spacing="video" />
        <MovieHistory movieId={movie.id} />
        {held && acquisition.data ? (
          <BlockedReleasesRow movie={movie} blocked={acquisition.data.blocklisted_total} />
        ) : null}
        {movie.overview ? (
          <>
            <SectionHeading title="About" spacing="video" />
            <About overview={movie.overview} />
          </>
        ) : null}
      </div>
      {phone ? null : <aside>{facets}</aside>}
    </div>
  );
}

function useMovieMutations(movie: MovieView) {
  const queryClient = useQueryClient();
  const reread = () => void invalidateLibrary(queryClient, "movies");
  const search = useSearchMissing({
    kind: "movie",
    id: movie.id,
    title: movie.title,
    seeks: movie.state === "available" ? "better_copy" : "file",
  });
  const monitor = useMutation({
    mutationFn: () => api.updateMovie(movie.id, { monitored: !movie.monitored }),
    onSuccess: reread,
  });
  const refresh = useMutation({
    mutationFn: () => api.refreshMovie(movie.id),
    onSuccess: () => {
      toast.success("Metadata refreshed");
      reread();
    },
  });
  return { search, monitor, refresh };
}

function useDeleteMovie(movie: MovieView) {
  const { deleteTitle, dialog } = useDeleteTitle();
  const handleDelete = async () => {
    await deleteTitle({
      name: movie.title,
      noun: "movie",
      leaving: `${movie.title} and its history leave cider.`,
      remove: (fromDisk) => api.deleteMovie(movie.id, fromDisk),
      leave: { to: "/admin/movies", titleKey: queryKeys.movie(movie.id), media: "movies" },
    });
  };
  return { handleDelete, dialog };
}

function useMovieActions(movie: MovieView) {
  const mutations = useMovieMutations(movie);
  const plexListing = usePlexLink("movie", movie.id, movie.last_imported_at != null);
  const { handleDelete, dialog } = useDeleteMovie(movie);
  const [editing, setEditing] = useState(false);
  const [picking, setPicking] = useState(false);
  return {
    ...mutations,
    plexListing,
    // Served only while the search seeks the movie, for a file or for a better copy.
    searchable: movie.next_search_at !== null,
    monitored: movie.monitored,
    handleDelete,
    handleEdit: () => setEditing(true),
    handleFindReleases: () => setPicking(true),
    dialogs: (
      <>
        {dialog}
        <MovieEditDialog open={editing} onOpenChange={setEditing} movie={movie} />
        <ReleasePickerDialog
          target={picking ? { kind: "movie", id: movie.id } : null}
          subject={movieReleasesSubject(movie)}
          profileId={movie.quality_profile_id}
          replaces={movie.last_imported_at == null ? undefined : pickReplaces(movie.quality)}
          onClose={() => setPicking(false)}
        />
      </>
    ),
  };
}

type MovieActions = ReturnType<typeof useMovieActions>;

function MovieMenu({ actions, phone }: { actions: MovieActions; phone: boolean }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant="outline"
          size="icon"
          className={phone ? PHONE_HEADER_ICON : HEADER_ICON}
          aria-label="More movie actions"
        >
          <Ellipsis />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {phone && actions.searchable ? (
          <DropdownMenuItem onSelect={actions.handleFindReleases}>
            <FindReleasesIcon />
            {FIND_RELEASES}
          </DropdownMenuItem>
        ) : null}
        <DropdownMenuItem onSelect={actions.handleEdit}>
          <Pencil />
          Edit
        </DropdownMenuItem>
        <DropdownMenuItem
          disabled={actions.monitor.isPending}
          onSelect={() => actions.monitor.mutate()}
        >
          {actions.monitored ? <EyeOff /> : <Eye />}
          {actions.monitored ? "Stop monitoring" : "Monitor"}
        </DropdownMenuItem>
        <DropdownMenuItem
          disabled={actions.refresh.isPending}
          onSelect={() => actions.refresh.mutate()}
        >
          <RefreshCw />
          Refresh metadata
        </DropdownMenuItem>
        {/* handleDelete settles its own failures in the delete dialog. */}
        <DropdownMenuItem variant="destructive" onSelect={() => void actions.handleDelete()}>
          <Trash2 />
          Delete movie
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function MovieActionRow({ actions, phone }: { actions: MovieActions; phone: boolean }) {
  const { searchable, search, plexListing, handleFindReleases } = actions;
  return (
    <>
      {searchable ? (
        <PrimaryAction
          phone={phone}
          icon={Search}
          label="Search now"
          busy={search.isPending}
          onAct={() => search.mutate()}
        />
      ) : null}
      <PlexHeaderButton phone={phone} kind="movie" listing={plexListing} />
      <FindReleasesButton phone={phone} leads={!searchable} onFind={handleFindReleases} />
      <MovieMenu actions={actions} phone={phone} />
    </>
  );
}

function MovieAlerts({ actions }: { actions: MovieActions }) {
  const { search, monitor, refresh } = actions;
  return (
    <ActionAlerts
      alerts={[
        { mutation: search, fallback: SEARCH_FAILED },
        { mutation: monitor, fallback: "Couldn't change whether it is monitored." },
        { mutation: refresh, fallback: "The metadata refresh failed." },
      ]}
    />
  );
}

const HISTORY_EVENTS: Readonly<
  Record<
    string,
    { icon: typeof Download; tone: string; title: string; names: "release" | "file" | "reason" }
  >
> = {
  grabbed: { icon: Download, tone: "text-status-downloading", title: "Grabbed", names: "release" },
  imported: { icon: CircleCheck, tone: "text-status-available", title: "Imported", names: "file" },
  upgraded: { icon: ArrowUp, tone: "text-status-available", title: "Upgraded", names: "file" },
  failed: { icon: CircleX, tone: "text-status-failed", title: "Failed", names: "reason" },
  deleted: { icon: Trash2, tone: "text-muted-foreground", title: "Deleted", names: "file" },
};

function historyEntry(row: MovieHistoryView): HistoryEntry {
  const event = HISTORY_EVENTS[row.event] ?? {
    icon: HistoryIcon,
    tone: "text-muted-foreground",
    title: row.event,
    names: "reason" as const,
  };
  const detail = row.detail ?? null;
  return {
    id: row.id,
    icon: event.icon,
    iconClassName: event.tone,
    title: event.title,
    release:
      detail === null || event.names === "reason"
        ? null
        : event.names === "file"
          ? fileName(detail)
          : detail,
    detail: event.names === "reason" && detail !== null ? failureLabel(detail) : null,
    at: row.created_at,
  };
}

function useMovieHistory(movieId: number) {
  return useQuery({
    queryKey: queryKeys.movieHistory(movieId),
    queryFn: ({ signal }) => api.movieHistory(movieId, signal),
  });
}

function MovieHistory({ movieId }: { movieId: number }) {
  const history = useMovieHistory(movieId);
  return (
    <QueryBand
      query={history}
      loading={<Skeleton className="h-24 rounded-lg" />}
      fallbackMessage="Couldn't read the movie's history."
    >
      {(rows) => (
        <HistoryFeed
          rows={rows.map(historyEntry)}
          empty="Nothing has been grabbed or imported for this movie yet."
        />
      )}
    </QueryBand>
  );
}
