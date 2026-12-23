import { useState } from "react";
import { Link } from "react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Check,
  Disc3,
  Download,
  Ellipsis,
  Eye,
  EyeOff,
  FolderInput,
  RefreshCw,
  Search,
  Trash2,
  type LucideIcon,
} from "lucide-react";
import { toast } from "sonner";

import { api, type AlbumDetailView, type AlbumRescanView } from "@/lib/api";
import { FIND_RELEASES, FindReleasesIcon } from "@/lib/findReleases";
import { releaseTypeSingularLabel, releaseYear, trackCountLabel } from "@/lib/musicMeta";
import { downloadProgressByAlbum } from "@/lib/queueProgress";
import { queryKeys } from "@/lib/queryKeys";
import { albumStateChip, BEST_QUALITY, notMonitored } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { invalidateLibrary } from "@/lib/ws";
import { useGetAlbum } from "@/hooks/useGetAlbum";
import { useLayout } from "@/hooks/useLayout";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { usePlexLink } from "@/hooks/usePlexLink";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import {
  ActionAlerts,
  DetailHeader,
  DetailRoute,
  HEADER_ACTION,
  HEADER_ICON,
  HeaderButton,
  PHONE_HEADER_ICON,
  PrimaryAction,
  ReadFailed,
  SectionHeading,
} from "@/components/blocks/detail-header";
import { ManualImportDialog } from "@/components/blocks/manual-import-dialog";
import { PlexAndReleases } from "@/components/blocks/plex-button";
import { QueryBand } from "@/components/blocks/query-band";
import { ReleasePickerDialog, type ReleaseTarget } from "@/components/blocks/release-picker";
import { ContentContainer } from "@/components/primitives/content-container";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";
import { useQueueContext } from "@/routes/admin/queueSocket";
import { AlbumHistory } from "@/routes/admin/album/album-history";
import { albumMainAction, type AlbumMainAction } from "@/routes/admin/album/main-action";
import { Tracks } from "@/routes/admin/album/tracks";

/** The album page (`/admin/albums/:id`): its header, tracklist with files, folder and history. */
export function AlbumDetail() {
  return (
    <DetailRoute
      read={(id) => ({
        queryKey: queryKeys.album(id),
        queryFn: ({ signal }) => api.getAlbum(id, signal),
      })}
      shape="cover"
      noun="album"
      icon={Disc3}
      back={{ label: "Back to music", to: "/admin/artists" }}
    >
      {(detail, id) => <AlbumPage key={id} detail={detail} />}
    </DetailRoute>
  );
}

function AlbumPage({ detail }: { detail: AlbumDetailView }) {
  const album = detail.album;
  const acquisition = useQuery({
    queryKey: queryKeys.albumAcquisition(album.id),
    queryFn: ({ signal }) => api.albumAcquisition(album.id, signal),
  });
  const { items } = useQueueContext();
  const progress = downloadProgressByAlbum(items ?? []).get(album.id);
  const [picker, setPicker] = useState<ReleaseTarget | null>(null);
  const handleFindReleases = () =>
    setPicker({ kind: "album", artistId: detail.artist_id, albumId: album.id });
  const actions = useAlbumActions(detail);
  const row = {
    actions,
    main: albumMainAction(detail),
    monitored: album.monitored,
    onFindReleases: handleFindReleases,
  };
  return (
    <ContentContainer>
      <DetailHeader
        art={{ shape: "cover", src: album.cover_art_url ?? null, alt: "", fallback: "disc" }}
        title={album.title}
        meta={<AlbumMeta detail={detail} />}
        state={{
          sentence: (
            <StatusChip
              status={albumStateChip(album, { progress: progress ?? null })}
              variant="line"
            />
          ),
          detail: <AcquisitionLine detail={detail} error={acquisition.error} />,
        }}
        actions={<AlbumActionRow {...row} phone={false} />}
        phoneActions={<AlbumActionRow {...row} phone />}
        back={{ label: detail.artist_name, to: titlePath("artist", detail.artist_id) }}
        phoneTitle="section"
      />
      <AlbumAlerts actions={actions} />
      <SectionHeading title="Tracks" count={detail.tracks.length} />
      <TracksBand detail={detail} onFindReleases={handleFindReleases} />
      <SectionHeading title="History" />
      <AlbumHistory
        lines={detail.history}
        acquisition={acquisition.data}
        onFindReleases={handleFindReleases}
      />
      {actions.dialogs}
      <AlbumPicker detail={detail} target={picker} onClose={() => setPicker(null)} />
    </ContentContainer>
  );
}

function TracksBand({
  detail,
  onFindReleases,
}: {
  detail: AlbumDetailView;
  onFindReleases: () => void;
}) {
  const layout = useLayout();
  const albumId = detail.album.id;
  const files = useQuery({
    queryKey: queryKeys.albumFiles(albumId),
    queryFn: ({ signal }) => api.listAlbumFiles(albumId, signal),
  });
  if (detail.tracks.length === 0) {
    return <p className="text-body text-muted-foreground">This album has no track list yet.</p>;
  }
  return (
    <QueryBand
      query={files}
      loading={<Skeleton className="h-40 rounded-lg" />}
      fallbackMessage="Couldn't read the album's files."
    >
      {(data) => (
        <Tracks detail={detail} files={data} layout={layout} onFindReleases={onFindReleases} />
      )}
    </QueryBand>
  );
}

function AlbumMeta({ detail }: { detail: AlbumDetailView }) {
  const album = detail.album;
  const phone = useLayout() === "phone";
  const year = releaseYear(album.released_at);
  const unwatched = album.best_quality_reached ? null : notMonitored(album);
  return (
    <>
      {releaseTypeSingularLabel(album.release_type)}
      {year === null ? null : ` · ${year}`}
      {" · "}
      <Link
        to={titlePath("artist", detail.artist_id)}
        className={phone ? undefined : "font-medium text-link"}
      >
        {detail.artist_name}
      </Link>
      {unwatched === null ? null : ` · ${unwatched}`}
    </>
  );
}

function AcquisitionLine({ detail, error }: { detail: AlbumDetailView; error: unknown }) {
  const album = detail.album;
  if (album.best_quality_reached) {
    return BEST_QUALITY;
  }
  if (error) {
    return <ReadFailed error={error} fallback="Couldn't read whether cider is searching for it." />;
  }
  return null;
}

function AlbumPicker({
  detail,
  target,
  onClose,
}: {
  detail: AlbumDetailView;
  target: ReleaseTarget | null;
  onClose: () => void;
}) {
  // The artist's quality profile names what the picker wants; read once it opens.
  const artist = useQuery({
    queryKey: queryKeys.artist(detail.artist_id),
    queryFn: ({ signal }) => api.getArtist(detail.artist_id, signal),
    enabled: target !== null,
  });
  return (
    <ReleasePickerDialog
      target={target}
      subject={`${detail.album.title} · ${detail.artist_name}`}
      {...(artist.data ? { profileId: artist.data.artist.quality_profile_id } : {})}
      onClose={onClose}
    />
  );
}

function rescanMessage(result: AlbumRescanView): string {
  const base = `Rescan complete: ${result.added} added, ${result.pruned} removed`;
  const deleted = result.removed > 0 ? `${base}, ${result.removed} duplicates deleted` : base;
  return result.ignored > 0 ? `${deleted}, ${result.ignored} ignored` : deleted;
}

function useDeleteAlbum(detail: AlbumDetailView) {
  const album = detail.album;
  const { deleteTitle, dialog } = useDeleteTitle();
  const tracks = trackCountLabel(album.track_count);
  const handleDelete = async () => {
    await deleteTitle({
      name: album.title,
      kind: "album",
      id: album.id,
      leaving: `${album.title}, its ${tracks} and their history leave cider.`,
      remove: (deleteFiles) => api.deleteAlbum(album.id, deleteFiles),
      leaveFor: titlePath("artist", detail.artist_id),
    });
  };
  return { handleDelete, dialog };
}

interface MenuProps {
  className: string;
  monitored: boolean;
  // Below `lg` only, and only for what the row does not draw.
  onFindReleases?: () => void;
  onMonitor?: () => void;
  onRefresh: () => void;
  refreshing: boolean;
  onDelete: () => void;
}

function AlbumMenu({
  className,
  monitored,
  onFindReleases,
  onMonitor,
  onRefresh,
  refreshing,
  onDelete,
}: MenuProps) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="outline" size="icon" className={className} aria-label="More album actions">
          <Ellipsis />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {onFindReleases === undefined ? null : (
          <DropdownMenuItem onSelect={onFindReleases}>
            <FindReleasesIcon />
            {FIND_RELEASES}
          </DropdownMenuItem>
        )}
        {onMonitor === undefined ? null : (
          <DropdownMenuItem onSelect={onMonitor}>
            {monitored ? <EyeOff /> : <Eye />}
            {monitored ? "Stop monitoring" : "Monitor"}
          </DropdownMenuItem>
        )}
        <DropdownMenuItem disabled={refreshing} onSelect={onRefresh}>
          <RefreshCw />
          Refresh & scan
        </DropdownMenuItem>
        <DropdownMenuItem variant="destructive" onSelect={onDelete}>
          <Trash2 />
          Delete album
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function useAlbumMutations(detail: AlbumDetailView) {
  const album = detail.album;
  const queryClient = useQueryClient();
  // Never rejects: a failed re-read shows in that query's own error state.
  const reread = () => void invalidateLibrary(queryClient, "music");
  const search = useSearchMissing({ kind: "album", id: album.id, title: album.title });
  const getAlbum = useGetAlbum();
  const monitor = useMutation({
    mutationFn: () => api.setAlbumMonitored(detail.artist_id, album.id, !album.monitored),
    onSuccess: reread,
  });
  const refresh = useMutation({
    mutationFn: () => api.refreshAlbum(album.id),
    onSuccess: (result) => {
      toast.success(rescanMessage(result));
      reread();
    },
  });
  return { artistId: detail.artist_id, search, getAlbum, monitor, refresh };
}

function useManualImport(albumId: number) {
  const [importing, setImporting] = useState(false);
  const dialog = importing ? (
    <ManualImportDialog albumId={albumId} onClose={() => setImporting(false)} />
  ) : null;
  return { handleOpen: () => setImporting(true), dialog };
}

function useAlbumActions(detail: AlbumDetailView) {
  const mutations = useAlbumMutations(detail);
  const { handleDelete, dialog } = useDeleteAlbum(detail);
  const manualImport = useManualImport(detail.album.id);
  const plexListing = usePlexLink({
    kind: "album",
    id: detail.album.id,
    onDisk: detail.album.have_track_count > 0,
  });
  return {
    ...mutations,
    plexListing,
    handleDelete,
    manualImport,
    dialogs: (
      <>
        {dialog}
        {manualImport.dialog}
      </>
    ),
  };
}

type AlbumActions = ReturnType<typeof useAlbumActions>;

interface ActionRowProps {
  actions: AlbumActions;
  main: AlbumMainAction | null;
  monitored: boolean;
  onFindReleases: () => void;
}

const MAIN_BUTTON = {
  get: { icon: Download, label: "Get album" },
  get_missing: { icon: Download, label: "Get missing tracks" },
  search: { icon: Search, label: "Search missing" },
} as const satisfies Record<AlbumMainAction["kind"], { icon: LucideIcon; label: string }>;

function MainButton({
  phone,
  main,
  actions: { artistId, search, getAlbum },
}: Pick<ActionRowProps, "actions"> & { phone: boolean; main: AlbumMainAction }) {
  const handleAct = () => {
    if (main.kind === "search") {
      search.mutate();
    } else {
      getAlbum.mutate({ artistId, releaseGroup: main.releaseGroup });
    }
  };
  return (
    <PrimaryAction
      phone={phone}
      {...MAIN_BUTTON[main.kind]}
      busy={search.isPending || getAlbum.isPending}
      onAct={handleAct}
    />
  );
}

function AlbumActionRow({
  phone,
  actions,
  main,
  monitored,
  onFindReleases,
}: ActionRowProps & { phone: boolean }) {
  const { plexListing, monitor, refresh, manualImport, handleDelete } = actions;
  // Get album monitors the album itself, so nothing else offers to beside it.
  const offersMonitor = main?.kind !== "get";
  const handleMonitor = () => monitor.mutate();
  return (
    <>
      {main === null ? null : <MainButton phone={phone} main={main} actions={actions} />}
      <PlexAndReleases
        phone={phone}
        kind="album"
        listing={plexListing}
        leads={main === null}
        onFind={onFindReleases}
      />
      <HeaderButton
        phone={phone}
        icon={FolderInput}
        label="Manual import"
        onClick={manualImport.handleOpen}
      />
      {phone || !offersMonitor ? null : (
        <Button
          variant="outline"
          className={HEADER_ACTION}
          aria-pressed={monitored}
          disabled={monitor.isPending}
          onClick={handleMonitor}
        >
          {monitored ? <Check /> : <Eye />}
          {monitored ? "Monitored" : "Monitor"}
        </Button>
      )}
      <AlbumMenu
        className={phone ? PHONE_HEADER_ICON : HEADER_ICON}
        monitored={monitored}
        {...(phone && main !== null ? { onFindReleases } : {})}
        {...(phone && offersMonitor ? { onMonitor: handleMonitor } : {})}
        onRefresh={() => refresh.mutate()}
        refreshing={refresh.isPending}
        // handleDelete settles its own failures in the delete dialog.
        onDelete={() => void handleDelete()}
      />
    </>
  );
}

function AlbumAlerts({ actions }: { actions: AlbumActions }) {
  const { search, getAlbum, monitor, refresh } = actions;
  return (
    <ActionAlerts
      alerts={[
        { mutation: search, fallback: SEARCH_FAILED },
        { mutation: getAlbum, fallback: "Couldn't get the album." },
        { mutation: monitor, fallback: "Couldn't change whether it is monitored." },
        { mutation: refresh, fallback: "The rescan failed." },
      ]}
    />
  );
}
