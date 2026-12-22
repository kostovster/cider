import { useEffect, useState } from "react";
import { Link, useNavigate } from "react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Controller, useForm, type Control } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
import { ArrowLeft, ChevronRight, Plus, Search, X } from "lucide-react";
import { toast } from "sonner";

import { api, ApiError, errorMessage, isLibraryOff } from "@/lib/api";
import type {
  AddArtistRequest,
  AddMovieRequest,
  AddSeriesRequest,
  AlbumCandidateView,
  AlbumView,
  ArtistCandidateView,
  ArtistView,
  MetadataProfileView,
  QualityProfileView,
  RootFolderView,
  SeasonMonitorInput,
} from "@/lib/api";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { profileWantsLabel, searchStartPhrase } from "@/lib/movieMeta";
import { albumAddedNotice, artistInitial, releaseTypeSingularLabel } from "@/lib/musicMeta";
import { titlePath } from "@/lib/titlePath";
import { cn, unreachable } from "@/lib/utils";
import { useGetAlbum } from "@/hooks/useGetAlbum";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { LibraryOff } from "@/components/blocks/library-off";
import { RowThumb } from "@/components/blocks/list-row";
import { Artwork, type Thumb } from "@/components/primitives/artwork";
import { kindThumb } from "@/components/primitives/kind-thumb";
import { EmptyState } from "@/components/primitives/empty-state";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { ErrorState } from "@/components/primitives/error-state";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogBody,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

import { settingsHref } from "@/routes/admin/settings/sections";
import type { AddPick, AddTitleKind, AddTitleModalState } from "@/store/add-title";

const SEASON_MONITORS = [
  { value: "LatestOnly", label: "Latest season only" },
  { value: "All", label: "All seasons" },
  { value: "None", label: "None" },
] as const satisfies ReadonlyArray<{ value: SeasonMonitorInput; label: string }>;

function configureSchema(kind: AddTitleKind) {
  return z.object({
    rootFolderId: z.string().min(1),
    profileId: z.string().min(1),
    metadataProfileId: kind === "artist" ? z.string().min(1) : z.string(),
    seasonMonitor: z.enum(SEASON_MONITORS.map((option) => option.value)),
    monitored: z.boolean(),
  });
}

type ConfigureValues = z.infer<ReturnType<typeof configureSchema>>;

interface KindCopy {
  title: string;
  searchLabel: string;
  searchPlaceholder: string;
  promptTitle: string;
  promptDescription: string;
  monitorLabel: string;
  rootFolderNoun: string;
}

const KIND_COPY: Record<AddTitleKind, KindCopy> = {
  movie: {
    title: "Add movie",
    searchLabel: "TMDB search",
    searchPlaceholder: "Search by title…",
    promptTitle: "Search TMDB to add a movie",
    promptDescription: "Find a film by title and configure how cider tracks it.",
    monitorLabel: "Monitor movie",
    rootFolderNoun: "movies",
  },
  series: {
    title: "Add series",
    searchLabel: "TMDB search",
    searchPlaceholder: "Search by title…",
    promptTitle: "Search TMDB to add a series",
    promptDescription: "Find a show by title and configure how cider tracks it.",
    monitorLabel: "Monitor all episodes",
    rootFolderNoun: "series",
  },
  artist: {
    title: "Add artist",
    searchLabel: "MusicBrainz search",
    searchPlaceholder: "Search for an artist…",
    promptTitle: "Search MusicBrainz to add an artist",
    promptDescription: "Find an artist by name and configure how cider tracks them.",
    monitorLabel: "Monitor all albums",
    rootFolderNoun: "music",
  },
};

type Candidate = AddPick["candidate"];

// Of the candidates, only an album declares `release_type` and only the two music ones `mb_id`.
function isAlbumCandidate(candidate: Candidate): candidate is AlbumCandidateView {
  return "release_type" in candidate;
}

function isArtistCandidate(candidate: Candidate): candidate is ArtistCandidateView {
  return "mb_id" in candidate && !("release_type" in candidate);
}

// The library's artist an album pick credits, matched by MusicBrainz id as the ⌘K palette matches one.
function heldArtistOf(
  album: AlbumCandidateView | null,
  artists: readonly ArtistView[] | undefined,
): ArtistView | null {
  const credited = album?.artist_mb_id;
  if (!credited) {
    return null;
  }
  return (artists ?? []).find((artist) => artist.mb_id === credited) ?? null;
}

function candidateTitle(candidate: Candidate): string {
  return isArtistCandidate(candidate) ? candidate.name : candidate.title;
}

function albumSecondary(candidate: AlbumCandidateView): string {
  const artist = candidate.artist_name ?? "Unknown artist";
  return `${artist} · ${releaseTypeSingularLabel(candidate.release_type)}`;
}

function artistSecondary(candidate: ArtistCandidateView): string | null {
  const parts = [candidate.country, candidate.disambiguation].filter((part): part is string =>
    Boolean(part),
  );
  return parts.length > 0 ? parts.join(" · ") : null;
}

function candidateKey(candidate: Candidate): string {
  if (isAlbumCandidate(candidate)) {
    return `rg-${candidate.mb_id}`;
  }
  if (isArtistCandidate(candidate)) {
    return `mb-${candidate.mb_id}`;
  }
  if ("tmdb_id" in candidate && typeof candidate.tmdb_id === "number") {
    return `tmdb-${candidate.tmdb_id}`;
  }
  return candidateTitle(candidate);
}

interface CatalogSearch {
  picks: AddPick[];
  loading: boolean;
  error: Error | null;
  partialError: string | null;
  retry: () => void;
}

function useCatalogSearch(kind: AddTitleKind, query: string, searching: boolean): CatalogSearch {
  const asked = (wanted: AddTitleKind) => searching && kind === wanted && query.length > 0;
  const movieLookup = useQuery({ ...queries.movieLookup(query), enabled: asked("movie") });
  const seriesLookup = useQuery({ ...queries.seriesLookup(query), enabled: asked("series") });
  const music = useMusicCatalogSearch(query, asked("artist"));
  if (kind === "artist") {
    return music;
  }
  const lookup = kind === "movie" ? movieLookup : seriesLookup;
  const picks: AddPick[] =
    kind === "movie"
      ? (movieLookup.data ?? []).map((candidate) => ({ kind, candidate }))
      : (seriesLookup.data ?? []).map((candidate) => ({ kind, candidate }));
  return {
    picks,
    loading: lookup.isLoading,
    error: lookup.error,
    partialError: null,
    retry: () => {
      // refetch never rejects; a failure renders the lookup error again.
      void lookup.refetch();
    },
  };
}

// The music search is blended: artist candidates and album (release-group)
// candidates run as two queries and render as one labelled list, so an album or
// VA-compilation title surfaces even though the library is artist-centric.
function useMusicCatalogSearch(query: string, enabled: boolean): CatalogSearch {
  const artistLookup = useQuery({ ...queries.artistLookup(query), enabled });
  const albumLookup = useQuery({ ...queries.albumLookup(query), enabled });
  const candidates = [...(artistLookup.data ?? []), ...(albumLookup.data ?? [])];
  // A failed leg is never silent: with results from the other leg it degrades to
  // a partial list plus a visible notice; with nothing to show it surfaces as the
  // full retryable error state.
  const error = artistLookup.error ?? albumLookup.error;
  return {
    picks: candidates.map((candidate) => ({ kind: "artist", candidate })),
    loading: artistLookup.isLoading || albumLookup.isLoading,
    error: candidates.length === 0 ? error : null,
    partialError:
      error && candidates.length > 0
        ? `${artistLookup.error ? "Artist" : "Album"} search failed, so the results are partial.`
        : null,
    retry: () => {
      // refetch never rejects; a failure renders the lookup error again.
      void artistLookup.refetch();
      void albumLookup.refetch();
    },
  };
}

export interface AddTitleModalProps {
  /** A pick opens the Add dialog with no search step to go back to. */
  opening: AddTitleModalState;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

export function AddTitleModal({ opening, open, onOpenChange }: AddTitleModalProps) {
  const kind = opening.step === "add" ? opening.pick.kind : opening.kind;
  const initialQuery = opening.step === "search" ? opening.query : "";
  const initialPick = opening.step === "add" ? opening.pick : null;
  const copy = KIND_COPY[kind];
  const layout = useLayout();
  const [draft, setDraft] = useState(initialQuery);
  const [query, setQuery] = useState(initialQuery);
  const [selected, setSelected] = useState<AddPick | null>(initialPick);

  // Reset the flow to its seeded state every time the modal opens, so a second
  // open (a different deep-link, a different kind) never shows stale results.
  useEffect(() => {
    if (open) {
      setDraft(initialQuery);
      setQuery(initialQuery);
      setSelected(initialPick);
    }
  }, [open, initialQuery, initialPick]);

  const rootFolders = useQuery({ ...queries.rootFolders(), enabled: open });
  const profiles = useQuery({ ...queries.qualityProfiles(), enabled: open });
  const metadataProfiles = useQuery({
    ...queries.metadataProfiles(),
    enabled: open && kind === "artist",
  });

  const searching = open && selected === null && initialPick === null;
  const catalog = useCatalogSearch(kind, query, searching);

  const mediaType = TITLE_LIBRARY[kind];
  const kindRootFolders = (rootFolders.data ?? []).filter(
    (folder) => folder.media_type === mediaType,
  );
  const kindProfiles = (profiles.data ?? []).filter((profile) => profile.media_type === mediaType);

  const handleSubmit = (event: React.SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setSelected(null);
    setQuery(draft.trim());
  };

  // An album pick whose artist the library holds adds just the album, so it
  // waits for the library's artists before it shows either way.
  const albumPick = selected === null ? null : albumOf(selected);
  const libraryArtists = useQuery({
    queryKey: queryKeys.artists({}),
    queryFn: ({ signal }) => api.listArtists({}, signal),
    enabled: open && albumPick !== null,
  });
  const heldArtist = heldArtistOf(albumPick, libraryArtists.data);

  // The Add dialog waits for the lists it defaults from, so its selects never
  // seed on an empty list.
  const listsReady =
    rootFolders.isSuccess &&
    profiles.isSuccess &&
    (kind !== "artist" || metadataProfiles.isSuccess);
  const listsError = rootFolders.error ?? profiles.error ?? metadataProfiles.error;
  const onBack = initialPick === null ? () => setSelected(null) : null;
  const pickBody = (pick: AddPick) => {
    const title = candidateTitle(pick.candidate);
    if (albumPick !== null && libraryArtists.error) {
      return (
        <PickError
          title={title}
          message={errorMessage(libraryArtists.error, "Couldn't read the library's artists.")}
          onRetry={() => {
            // refetch never rejects; a failure renders this error state again.
            void libraryArtists.refetch();
          }}
        />
      );
    }
    if (albumPick !== null && !libraryArtists.isSuccess) {
      return <PickLoading title={title} />;
    }
    if (albumPick !== null && heldArtist !== null) {
      return (
        <HeldArtistStep
          layout={layout}
          pick={pick}
          album={albumPick}
          artist={heldArtist}
          onBack={onBack}
          onCancel={() => onOpenChange(false)}
          onAdded={() => onOpenChange(false)}
        />
      );
    }
    if (listsError) {
      return (
        <PickError
          title={title}
          message={errorMessage(listsError, "Couldn't load the settings.")}
          onRetry={() => {
            // refetch never rejects; a failure renders this error state again.
            void rootFolders.refetch();
            void profiles.refetch();
            void metadataProfiles.refetch();
          }}
        />
      );
    }
    if (!listsReady) {
      return <PickLoading title={title} />;
    }
    return (
      <ConfigureStep
        layout={layout}
        pick={pick}
        rootFolders={kindRootFolders}
        profiles={kindProfiles}
        metadataProfiles={metadataProfiles.data ?? []}
        onBack={onBack}
        onCancel={() => onOpenChange(false)}
        onAdded={() => onOpenChange(false)}
      />
    );
  };
  const body = selected ? (
    pickBody(selected)
  ) : (
    <>
      <DialogHeader
        chrome={false}
        className="flex-row items-center gap-2.5 border-b border-border px-4.5 py-4 text-left"
      >
        <span className="text-link" aria-hidden>
          <Plus className="size-4.5" strokeWidth={2.25} />
        </span>
        <DialogTitle className="text-[15px]">{copy.title}</DialogTitle>
        <DialogDescription className="sr-only">{copy.promptDescription}</DialogDescription>
      </DialogHeader>
      <SearchStep
        copy={copy}
        draft={draft}
        onDraftChange={setDraft}
        onSubmit={handleSubmit}
        off={
          isLibraryOff(catalog.error) ? (
            <LibraryOff media={mediaType} onLeave={() => onOpenChange(false)} />
          ) : null
        }
        hasQuery={query.length > 0}
        loading={catalog.loading}
        error={catalog.error}
        partialError={catalog.partialError}
        picks={catalog.picks}
        onRetry={catalog.retry}
        onSelect={setSelected}
      />
    </>
  );

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        className={cn(
          "gap-0 p-0",
          layout === "desktop"
            ? "top-30 left-content-center max-w-130 translate-y-0 sm:max-w-130"
            : "top-auto bottom-0 left-0 max-h-[92dvh] max-w-none translate-x-0 translate-y-0 overflow-y-auto rounded-none rounded-t-2xl border-x-0 border-b-0 pr-(--inset-right) pl-(--inset-left) data-[state=closed]:zoom-out-100 data-[state=open]:zoom-in-100 sm:max-w-none",
        )}
      >
        {layout === "phone" ? (
          <div aria-hidden className="mx-auto mt-2 h-1 w-9 shrink-0 rounded-full bg-input" />
        ) : null}
        {body}
      </DialogContent>
    </Dialog>
  );
}

function PickError({
  title,
  message,
  onRetry,
}: {
  title: string;
  message: string;
  onRetry: () => void;
}) {
  return (
    <div className="p-6">
      <DialogTitle className="sr-only">{title}</DialogTitle>
      <ErrorState message={message} onRetry={onRetry} />
    </div>
  );
}

function PickLoading({ title }: { title: string }) {
  return (
    <div className="flex flex-col gap-4 p-6" aria-busy>
      <DialogTitle className="sr-only">{title}</DialogTitle>
      <Skeleton className="h-21 w-full rounded-md" />
      <Skeleton className="h-9 w-full rounded-md" />
      <Skeleton className="h-9 w-full rounded-md" />
    </div>
  );
}

function SearchStep({
  copy,
  draft,
  onDraftChange,
  onSubmit,
  off,
  hasQuery,
  loading,
  error,
  partialError,
  picks,
  onRetry,
  onSelect,
}: {
  copy: KindCopy;
  /** Shown in place of the results while the library is off. */
  off: React.ReactNode;
  draft: string;
  onDraftChange: (value: string) => void;
  onSubmit: (event: React.SubmitEvent<HTMLFormElement>) => void;
  hasQuery: boolean;
  loading: boolean;
  error: unknown;
  partialError: string | null;
  picks: AddPick[];
  onRetry: () => void;
  onSelect: (pick: AddPick) => void;
}) {
  return (
    <div className="flex flex-col gap-4 px-4.5 py-4">
      <form className="flex items-end gap-3" onSubmit={onSubmit}>
        <div className="flex flex-1 flex-col gap-1.5">
          <Label htmlFor="add-title-query">{copy.searchLabel}</Label>
          <Input
            id="add-title-query"
            value={draft}
            onChange={(event) => onDraftChange(event.target.value)}
            placeholder={copy.searchPlaceholder}
            autoFocus
          />
        </div>
        <Button type="submit">Search</Button>
      </form>

      {hasQuery && !loading && partialError ? (
        <p className="rounded-md border border-status-failed/40 bg-status-failed/10 px-3 py-2 text-xs text-foreground">
          {partialError}
        </p>
      ) : null}

      <div className="max-h-[46vh] overflow-y-auto">
        {off ?? (
          <SearchResults
            copy={copy}
            hasQuery={hasQuery}
            loading={loading}
            error={error}
            picks={picks}
            onRetry={onRetry}
            onSelect={onSelect}
          />
        )}
      </div>
    </div>
  );
}

function SearchResults({
  copy,
  hasQuery,
  loading,
  error,
  picks,
  onRetry,
  onSelect,
}: {
  copy: KindCopy;
  hasQuery: boolean;
  loading: boolean;
  error: unknown;
  picks: AddPick[];
  onRetry: () => void;
  onSelect: (pick: AddPick) => void;
}) {
  if (!hasQuery) {
    return (
      <EmptyState
        icon={Search}
        variant="first-run"
        title={copy.promptTitle}
        description={copy.promptDescription}
      />
    );
  }
  if (loading) {
    return <CandidateListSkeleton />;
  }
  if (error) {
    return <ErrorState message={errorMessage(error, "Lookup failed.")} onRetry={onRetry} />;
  }
  if (picks.length === 0) {
    return (
      <EmptyState
        icon={Search}
        variant="zero-results"
        title="No matches"
        description="Try a different or more specific search term."
      />
    );
  }
  return (
    <ul className="flex flex-col gap-1">
      {picks.map((pick) => (
        <li key={candidateKey(pick.candidate)}>
          <CandidateRow
            candidate={pick.candidate}
            kind={pick.kind}
            onSelect={() => onSelect(pick)}
          />
        </li>
      ))}
    </ul>
  );
}

function CandidateRow({
  candidate,
  kind,
  onSelect,
}: {
  candidate: Candidate;
  kind: AddTitleKind;
  onSelect: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onSelect}
      className="flex w-full items-center gap-3.5 rounded-md px-2.5 py-2.5 text-left transition-colors outline-none hover:bg-sidebar-accent focus-visible:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-ring hover:[&_.text-muted-foreground]:text-foreground focus-visible:[&_.text-muted-foreground]:text-foreground"
    >
      {isAlbumCandidate(candidate) ? (
        <>
          <RowThumb
            thumb={{ shape: "cover", src: candidate.cover_art_url, alt: "", fallback: "disc" }}
          />
          <div className="min-w-0 flex-1">
            <p className="truncate text-body font-medium">
              {candidate.title}
              {candidate.year ? (
                <span className="font-normal text-muted-foreground"> · {candidate.year}</span>
              ) : null}
            </p>
            <p className="truncate text-xs text-muted-foreground">{albumSecondary(candidate)}</p>
          </div>
          <span className="shrink-0 rounded-sm border border-border px-1.5 py-0.5 text-[10px] tracking-wide text-muted-foreground uppercase">
            {releaseTypeSingularLabel(candidate.release_type)}
          </span>
        </>
      ) : isArtistCandidate(candidate) ? (
        <>
          <div
            className="flex size-11 shrink-0 items-center justify-center rounded-full border border-border bg-accent text-base font-semibold text-accent-foreground"
            aria-hidden
          >
            {artistInitial(candidate.name)}
          </div>
          <div className="min-w-0 flex-1">
            <p className="truncate text-body font-medium">{candidate.name}</p>
            {artistSecondary(candidate) ? (
              <p className="truncate text-xs text-muted-foreground">{artistSecondary(candidate)}</p>
            ) : null}
          </div>
          <span className="shrink-0 rounded-sm border border-border px-1.5 py-0.5 text-[10px] tracking-wide text-muted-foreground uppercase">
            Artist
          </span>
        </>
      ) : (
        <>
          <RowThumb
            thumb={{
              shape: "poster",
              src: candidate.poster_url ?? null,
              alt: "",
              fallback: kind === "series" ? "tv" : "film",
            }}
          />
          <div className="min-w-0 flex-1">
            <p className="truncate text-body font-medium">
              {candidate.title}
              {candidate.year ? (
                <span className="font-normal text-muted-foreground"> · {candidate.year}</span>
              ) : null}
            </p>
            {candidate.overview ? (
              <p className="line-clamp-2 text-xs text-muted-foreground">{candidate.overview}</p>
            ) : null}
          </div>
        </>
      )}
      <ChevronRight className="size-4 shrink-0 text-muted-foreground" aria-hidden />
    </button>
  );
}

function CandidateListSkeleton() {
  return (
    <div data-testid="candidate-list-skeleton" aria-hidden className="flex flex-col gap-1">
      {Array.from({ length: 4 }, (_, index) => (
        <div key={index} className="flex items-center gap-3.5 px-2.5 py-2.5">
          <Skeleton className="h-15 w-10 shrink-0 rounded-sm" />
          <div className="flex flex-1 flex-col gap-2">
            <Skeleton className="h-4 w-1/2" />
            <Skeleton className="h-3 w-3/4" />
          </div>
        </div>
      ))}
    </div>
  );
}

function candidateMeta({ kind, candidate }: AddPick): string {
  const parts: (string | null | undefined)[] = isAlbumCandidate(candidate)
    ? [
        "Album",
        candidate.artist_name,
        candidate.year ? String(candidate.year) : null,
        "MusicBrainz",
      ]
    : isArtistCandidate(candidate)
      ? ["Artist", artistSecondary(candidate), "MusicBrainz"]
      : [
          kind === "series" ? "Series" : "Movie",
          candidate.year ? String(candidate.year) : null,
          "TMDB",
        ];
  return parts.filter((part): part is string => Boolean(part)).join(" · ");
}

function candidateThumb(pick: AddPick): Thumb {
  if (pick.kind !== "artist") {
    return kindThumb(pick.kind, pick.candidate.poster_url ?? null);
  }
  return isAlbumCandidate(pick.candidate)
    ? kindThumb("album", pick.candidate.cover_art_url)
    : kindThumb("artist", null);
}

// An album pick sends it unasked: the add gets the picked album whatever the profile allows, and
// the profile decides only what the artist releases later.
function defaultMetadataProfileId(metadataProfiles: readonly MetadataProfileView[]): string {
  const preferred = metadataProfiles.find((profile) => profile.is_default);
  return preferred ? String(preferred.id) : "";
}

function albumOf(pick: AddPick): AlbumCandidateView | null {
  return isAlbumCandidate(pick.candidate) ? pick.candidate : null;
}

function addIds(pick: AddPick) {
  const album = albumOf(pick);
  return {
    seriesTmdbId: pick.kind === "series" ? (pick.candidate.tmdb_id ?? null) : null,
    // An album candidate adds its credited artist; a creditless album cannot be added.
    artistMbId:
      pick.kind !== "artist" ? null : album ? (album.artist_mb_id ?? null) : pick.candidate.mb_id,
    releaseGroupMbId: album ? album.mb_id : null,
  };
}

// The server starts the added title's search itself; the toast says when it starts.
function useAddTitle(pick: AddPick, onAdded: () => void) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { kind } = pick;
  const pickedAlbum = albumOf(pick);

  const added = (message: string, path: string) => {
    // The new title counts toward its quality profile's title count.
    void queryClient.invalidateQueries({ queryKey: queryKeys.qualityProfiles() });
    toast.success(message);
    onAdded();
    navigate(path);
  };
  const searchedNow = (title: string, monitored: boolean) =>
    monitored ? `Added “${title}”, searching now` : `Added “${title}”`;
  // The add monitors the picked album alone, and answers the artist.
  const addedAlbum = async (artistId: number, title: string) => {
    let album: AlbumView | undefined;
    try {
      const detail = await queryClient.fetchQuery({
        queryKey: queryKeys.artist(artistId),
        queryFn: ({ signal }) => api.getArtist(artistId, signal),
        staleTime: 0,
      });
      album = detail.albums.find((candidate) => candidate.monitored);
    } catch {
      // The add went through; the artist's page reads the same address and shows what failed.
    }
    if (album === undefined) {
      added(`Added “${title}”`, titlePath("artist", artistId));
    } else {
      added(albumAddedNotice(album), titlePath("album", album.id));
    }
  };

  const addMovie = useMutation({
    mutationFn: (body: AddMovieRequest) => api.addMovie(body),
    onSuccess: (movie) =>
      added(`Added “${movie.title}”, ${searchStartPhrase(movie)}`, titlePath("movie", movie.id)),
  });
  const addSeries = useMutation({
    mutationFn: (body: AddSeriesRequest) => api.addSeries(body),
    onSuccess: (series) =>
      added(searchedNow(series.title, series.monitored), titlePath("series", series.id)),
  });
  const addArtist = useMutation({
    mutationFn: (body: AddArtistRequest) => api.addArtist(body),
    // Awaited, so the dialog stays pending until the picked album's page can open.
    onSuccess: (artist) =>
      pickedAlbum === null
        ? added(searchedNow(artist.name, artist.monitored), titlePath("artist", artist.id))
        : addedAlbum(artist.id, pickedAlbum.title),
    onError: (err: unknown, body) => {
      // A 409 has two causes. The artist is already tracked (an artist pick of a
      // held artist, or an album pick while the library's artist list did not yet
      // show it): that artist opens instead of dead-ending. Or another artist's
      // album holds the picked release group: no artist matches, and the refusal
      // stays in the dialog.
      if (err instanceof ApiError && err.status === 409) {
        // Fire-and-forget is safe: a failed lookup leaves the 409 shown in the dialog.
        void api.listArtists().then((artists) => {
          const existing = artists.find((artist) => artist.mb_id === body.mb_id);
          if (existing) {
            toast.info(`“${existing.name}” is already in the library, so it opens instead.`);
            onAdded();
            navigate(titlePath("artist", existing.id));
          }
        });
      }
    },
  });

  const { seriesTmdbId, artistMbId, releaseGroupMbId } = addIds(pick);

  const add = (values: ConfigureValues) => {
    const placement = {
      root_folder_id: Number(values.rootFolderId),
      quality_profile_id: Number(values.profileId),
    };
    switch (pick.kind) {
      case "movie":
        // A movie is monitored by definition: the modal shows no monitor toggle for it.
        addMovie.mutate({
          tmdb_id: pick.candidate.tmdb_id,
          ...placement,
          monitored: true,
        });
        return;
      case "series":
        if (seriesTmdbId === null) {
          return;
        }
        addSeries.mutate({
          tmdb_id: seriesTmdbId,
          ...placement,
          season_monitor: values.seasonMonitor,
          monitored: values.monitored,
        });
        return;
      case "artist":
        if (artistMbId === null) {
          return;
        }
        addArtist.mutate({
          mb_id: artistMbId,
          ...placement,
          metadata_profile_id: Number(values.metadataProfileId),
          monitored: values.monitored,
          ...(releaseGroupMbId === null ? {} : { release_group_mb_id: releaseGroupMbId }),
        });
        return;
      default:
        return unreachable(pick, `Unknown add kind: ${JSON.stringify(pick)}`);
    }
  };

  return {
    add,
    unaddable: kind === "series" ? seriesTmdbId === null : kind === "artist" && artistMbId === null,
    pending: addMovie.isPending || addSeries.isPending || addArtist.isPending,
    failure: addMovie.error ?? addSeries.error ?? addArtist.error,
  };
}

function ConfigureHeader({
  pick,
  phone,
  onBack,
}: {
  pick: AddPick;
  phone: boolean;
  onBack: (() => void) | null;
}) {
  const thumb = candidateThumb(pick);
  return (
    <DialogHeader
      chrome={false}
      className={cn("flex-row items-start gap-4 text-left", phone ? "px-4 pt-4" : "px-6 pt-5")}
    >
      <Artwork
        thumb={thumb}
        size="w185"
        lazy
        className={cn(
          "shrink-0 overflow-hidden rounded-md bg-secondary",
          thumb.shape === "poster" ? "h-21 w-14" : "size-14",
          thumb.shape === "round" && "rounded-full",
        )}
        glyphClassName="size-[40%]"
      />
      <div className="min-w-0 flex-1">
        <DialogTitle className="text-section">{candidateTitle(pick.candidate)}</DialogTitle>
        <DialogDescription className={cn("mt-1", phone ? "text-small" : "text-body")}>
          {candidateMeta(pick)}
        </DialogDescription>
        {onBack ? (
          <button
            type="button"
            onClick={onBack}
            className="mt-1 -ml-1 inline-flex min-h-11 items-center gap-1.5 rounded-sm px-1 text-small text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring lg:min-h-0"
          >
            <ArrowLeft className="size-3.5" aria-hidden />
            Back to results
          </button>
        ) : null}
      </div>
      {phone ? null : (
        <DialogClose asChild>
          <Button variant="ghost" size="icon" aria-label="Close">
            <X className="size-4" />
          </Button>
        </DialogClose>
      )}
    </DialogHeader>
  );
}

const NOTICE =
  "rounded-md border border-status-failed/40 bg-status-failed/10 px-3 py-2 text-xs text-foreground";

function ConfigureNotices({
  pick,
  unaddable,
  hasRootFolder,
}: {
  pick: AddPick;
  unaddable: boolean;
  hasRootFolder: boolean;
}) {
  const album = albumOf(pick);
  return (
    <>
      {album !== null && !unaddable ? (
        <p className="text-small text-muted-foreground">
          This adds {album.artist_name ?? "the artist"} too, and gets only this album.
        </p>
      ) : null}

      {pick.kind === "series" && unaddable ? (
        <p className={NOTICE}>
          This result has no TMDB id, so it cannot be added. Try a different match.
        </p>
      ) : null}

      {album !== null && unaddable ? (
        <p className={NOTICE}>
          This release carries no artist credit, so it cannot be added. Try a different match.
        </p>
      ) : null}

      {hasRootFolder ? null : (
        <p className={NOTICE}>
          No root folder is configured for {KIND_COPY[pick.kind].rootFolderNoun}, so this cannot be
          added yet.{" "}
          <Link
            to={settingsHref("library", "root-folders")}
            className="font-medium text-foreground underline"
          >
            Add one in Settings → Library
          </Link>
          .
        </p>
      )}
    </>
  );
}

type SelectName = "rootFolderId" | "profileId" | "seasonMonitor" | "metadataProfileId";

function SelectField({
  control,
  name,
  id,
  label,
  hint,
  placeholder,
  triggerClassName,
  options,
}: {
  control: Control<ConfigureValues>;
  name: SelectName;
  id: string;
  label: string;
  hint?: string | undefined;
  placeholder?: string;
  triggerClassName: string;
  options: readonly { value: string; label: string }[];
}) {
  return (
    <Field id={id} label={label} hint={hint}>
      <Controller
        control={control}
        name={name}
        render={({ field }) => (
          <Select value={field.value} onValueChange={field.onChange}>
            <SelectTrigger id={id} className={triggerClassName}>
              <SelectValue placeholder={placeholder} />
            </SelectTrigger>
            <SelectContent>
              {options.map((option) => (
                <SelectItem key={option.value} value={option.value}>
                  {option.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        )}
      />
    </Field>
  );
}

function SwitchField({
  control,
  name,
  id,
  label,
  phone,
}: {
  control: Control<ConfigureValues>;
  name: "monitored";
  id: string;
  label: string;
  phone: boolean;
}) {
  return (
    <Controller
      control={control}
      name={name}
      render={({ field }) => (
        <SwitchRow
          id={id}
          label={label}
          checked={field.value}
          onChange={field.onChange}
          phone={phone}
        />
      )}
    />
  );
}

function KindField({
  kind,
  control,
  triggerClassName,
  metadataProfiles,
}: {
  kind: Exclude<AddTitleKind, "movie">;
  control: Control<ConfigureValues>;
  triggerClassName: string;
  metadataProfiles: readonly MetadataProfileView[];
}) {
  return kind === "series" ? (
    <SelectField
      control={control}
      name="seasonMonitor"
      id="add-season-monitor"
      label="Monitor seasons"
      triggerClassName={triggerClassName}
      options={SEASON_MONITORS}
    />
  ) : (
    <SelectField
      control={control}
      name="metadataProfileId"
      id="add-metadata-profile"
      label="Metadata profile"
      placeholder="Select…"
      triggerClassName={triggerClassName}
      options={metadataProfiles.map((option) => ({
        value: String(option.id),
        label: option.name,
      }))}
    />
  );
}

function ConfigureStep({
  layout,
  pick,
  rootFolders,
  profiles,
  metadataProfiles,
  onBack,
  onCancel,
  onAdded,
}: {
  layout: Layout;
  pick: AddPick;
  rootFolders: RootFolderView[];
  profiles: QualityProfileView[];
  metadataProfiles: MetadataProfileView[];
  // Back to the search results; `null` when the modal opened on this candidate.
  onBack: (() => void) | null;
  onCancel: () => void;
  onAdded: () => void;
}) {
  const { kind, candidate } = pick;
  const copy = KIND_COPY[kind];
  const pickedAlbum = isAlbumCandidate(candidate);
  const phone = layout === "phone";
  const form = useForm<ConfigureValues>({
    resolver: zodResolver(configureSchema(kind)),
    mode: "onChange",
    defaultValues: {
      rootFolderId: rootFolders[0] ? String(rootFolders[0].id) : "",
      profileId: profiles[0] ? String(profiles[0].id) : "",
      metadataProfileId: defaultMetadataProfileId(metadataProfiles),
      seasonMonitor: "LatestOnly",
      monitored: true,
    },
  });
  const { add, unaddable, pending, failure } = useAddTitle(pick, onAdded);
  const profileId = form.watch("profileId");
  const profile = profiles.find((p) => String(p.id) === profileId);

  return (
    <>
      <ConfigureHeader pick={pick} phone={phone} onBack={onBack} />

      <DialogBody
        className={cn("mx-0 my-0 flex flex-col gap-4", phone ? "px-4 py-4" : "px-6 py-4")}
      >
        <ConfigureNotices
          pick={pick}
          unaddable={unaddable}
          hasRootFolder={rootFolders.length > 0}
        />

        <SelectField
          control={form.control}
          name="rootFolderId"
          id="add-root-folder"
          label="Root folder"
          placeholder="Select…"
          triggerClassName="w-full font-mono"
          options={rootFolders.map((folder) => ({ value: String(folder.id), label: folder.path }))}
        />
        <SelectField
          control={form.control}
          name="profileId"
          id="add-quality-profile"
          label="Quality profile"
          hint={profile ? profileWantsLabel(profile) : undefined}
          placeholder="Select…"
          triggerClassName="w-full"
          options={profiles.map((option) => ({ value: String(option.id), label: option.name }))}
        />
        {kind !== "movie" && !pickedAlbum ? (
          <>
            <KindField
              kind={kind}
              control={form.control}
              triggerClassName="w-full"
              metadataProfiles={metadataProfiles}
            />
            <SwitchField
              control={form.control}
              name="monitored"
              id="add-monitored"
              label={copy.monitorLabel}
              phone={phone}
            />
          </>
        ) : null}

        <AddFailure failure={failure} title={candidateTitle(candidate)} />
      </DialogBody>

      <AddFooter phone={phone} onCancel={onCancel}>
        <AddButton
          phone={phone}
          label={pickedAlbum ? "Add album" : copy.title}
          pending={pending}
          disabled={!form.formState.isValid || unaddable}
          // handleSubmit catches nothing: add's mutations report their own failures.
          onClick={() => void form.handleSubmit(add)()}
        />
      </AddFooter>
    </>
  );
}

// An album of an artist the library holds adds just that album: there is no
// placement to choose, so no form either.
function HeldArtistStep({
  layout,
  pick,
  album,
  artist,
  onBack,
  onCancel,
  onAdded,
}: {
  layout: Layout;
  pick: AddPick;
  album: AlbumCandidateView;
  artist: ArtistView;
  onBack: (() => void) | null;
  onCancel: () => void;
  onAdded: () => void;
}) {
  const phone = layout === "phone";
  const navigate = useNavigate();
  const getAlbum = useGetAlbum(artist.id);
  const handleAdd = () =>
    getAlbum.mutate(album.mb_id, {
      onSuccess: (added) => {
        onAdded();
        navigate(titlePath("album", added.id));
      },
    });
  return (
    <>
      <ConfigureHeader pick={pick} phone={phone} onBack={onBack} />

      <DialogBody
        className={cn("mx-0 my-0 flex flex-col gap-4", phone ? "px-4 py-4" : "px-6 py-4")}
      >
        <p className="text-small text-muted-foreground">
          {artist.name} is in your library; this adds the album to it.
        </p>
        <AddFailure failure={getAlbum.error} title={album.title} />
      </DialogBody>

      <AddFooter phone={phone} onCancel={onCancel}>
        <AddButton
          phone={phone}
          label="Add album"
          pending={getAlbum.isPending}
          disabled={false}
          onClick={handleAdd}
        />
      </AddFooter>
    </>
  );
}

function AddButton({
  phone,
  label,
  pending,
  disabled,
  onClick,
}: {
  phone: boolean;
  label: string;
  pending: boolean;
  disabled: boolean;
  onClick: () => void;
}) {
  return (
    <Button
      onClick={onClick}
      disabled={disabled || pending}
      className={
        phone ? "h-11 w-full text-body-m" : cn(DESKTOP_ROW_ACTION, "border border-transparent")
      }
    >
      <Plus aria-hidden />
      {pending ? "Adding…" : label}
    </Button>
  );
}

function AddFailure({ failure, title }: { failure: unknown; title: string }) {
  return failure ? (
    <p
      role="alert"
      className="rounded-md bg-status-failed-soft px-3 py-2 text-small text-status-failed"
    >
      {errorMessage(failure, `Couldn't add ${title}.`)}
    </p>
  ) : null;
}

function AddFooter({
  phone,
  onCancel,
  children,
}: {
  phone: boolean;
  onCancel: () => void;
  children: React.ReactNode;
}) {
  return phone ? (
    <div className="border-t border-border px-4 pt-2 pb-[max(1rem,var(--inset-bottom))]">
      {children}
    </div>
  ) : (
    <div className="flex justify-end gap-2 border-t border-border px-6 py-4">
      <Button variant="outline" className={DESKTOP_ROW_ACTION} onClick={onCancel}>
        Cancel
      </Button>
      {children}
    </div>
  );
}

function Field({
  id,
  label,
  hint,
  children,
}: {
  id: string;
  label: string;
  hint?: string | undefined;
  children: React.ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor={id}>{label}</Label>
      {children}
      {hint ? <span className="text-small text-muted-foreground">{hint}</span> : null}
    </div>
  );
}

function SwitchRow({
  id,
  label,
  checked,
  onChange,
  phone,
}: {
  id: string;
  label: string;
  checked: boolean;
  onChange: (checked: boolean) => void;
  phone: boolean;
}) {
  return (
    <div className="flex min-h-11 items-center justify-between gap-4">
      <Label htmlFor={id} className={cn(phone && "text-body-m")}>
        {label}
      </Label>
      <span className="flex w-13 shrink-0 justify-center">
        <Switch id={id} size="drawn" checked={checked} onCheckedChange={onChange} />
      </span>
    </div>
  );
}
