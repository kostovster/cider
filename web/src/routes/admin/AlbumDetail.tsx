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
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import { toast } from "sonner";

import { api, type AlbumDetailView, type AlbumRescanView } from "@/lib/api";
import { FIND_RELEASES, FindReleasesIcon } from "@/lib/findReleases";
import { releaseTypeSingularLabel, releaseYear, trackCountLabel } from "@/lib/musicMeta";
import { downloadProgressByAlbum } from "@/lib/queueProgress";
import { queryKeys } from "@/lib/queryKeys";
import { albumStateChip, isMissing, stoppedWatchingText } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { invalidateLibrary } from "@/lib/ws";
import { useLayout } from "@/hooks/useLayout";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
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
import { QueryBand } from "@/components/blocks/query-band";
import { ReleasePickerDialog, type ReleaseTarget } from "@/components/blocks/release-picker";
import { ContentContainer } from "@/components/primitives/content-container";
import { useReturnFocus } from "@/components/primitives/guarded-dialog";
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
  const row = { actions, monitored: album.monitored, onFindReleases: handleFindReleases };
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
      {phone ? null : ` · ${album.monitored ? "Monitored" : "Not monitored"}`}
    </>
  );
}

function AcquisitionLine({ detail, error }: { detail: AlbumDetailView; error: unknown }) {
  const album = detail.album;
  if (!album.monitored && album.auto_unmonitored_at) {
    return stoppedWatchingText(album.auto_unmonitored_at);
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
      noun: "album",
      leaving: `${album.title}, its ${tracks} and their history leave cider.`,
      remove: (deleteFiles) => api.deleteAlbum(album.id, deleteFiles),
      leave: {
        to: titlePath("artist", detail.artist_id),
        titleKey: queryKeys.album(album.id),
        media: "music",
      },
    });
  };
  return { handleDelete, dialog };
}

interface MenuProps {
  className: string;
  monitored: boolean;
  // Below `lg` only, where the row draws no Monitored button.
  onMonitor?: () => void;
  onFindReleases: () => void;
  onRefresh: () => void;
  refreshing: boolean;
  onDelete: () => void;
}

function AlbumMenu({
  className,
  monitored,
  onMonitor,
  onFindReleases,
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
        {onMonitor === undefined ? null : (
          <DropdownMenuItem onSelect={onMonitor}>
            {monitored ? <EyeOff /> : <Eye />}
            {monitored ? "Stop monitoring" : "Monitor"}
          </DropdownMenuItem>
        )}
        <DropdownMenuItem onSelect={onFindReleases}>
          <FindReleasesIcon />
          {FIND_RELEASES}
        </DropdownMenuItem>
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
  const reread = () => void invalidateLibrary(queryClient, "music");
  const search = useSearchMissing({ kind: "album", id: album.id, title: album.title });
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
  return { search, monitor, refresh };
}

function useManualImport(albumId: number) {
  const [importing, setImporting] = useState(false);
  const returnFocus = useReturnFocus<HTMLButtonElement>();
  const dialog = importing ? (
    <ManualImportDialog
      albumId={albumId}
      onClose={() => setImporting(false)}
      onCloseAutoFocus={returnFocus.onCloseAutoFocus}
    />
  ) : null;
  return { handleOpen: () => setImporting(true), ref: returnFocus.ref, dialog };
}

function useAlbumActions(detail: AlbumDetailView) {
  const mutations = useAlbumMutations(detail);
  const { handleDelete, dialog } = useDeleteAlbum(detail);
  const manualImport = useManualImport(detail.album.id);
  return {
    ...mutations,
    missing: isMissing(detail.album),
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
  monitored: boolean;
  onFindReleases: () => void;
}

function menuProps({ actions, monitored, onFindReleases }: ActionRowProps) {
  return {
    monitored,
    onFindReleases,
    onRefresh: () => actions.refresh.mutate(),
    refreshing: actions.refresh.isPending,
    onDelete: () => void actions.handleDelete(),
  };
}

// Below `lg` the menu carries Monitored, as drawn.
function AlbumActionRow({ phone, ...props }: ActionRowProps & { phone: boolean }) {
  const { missing, search, monitor, manualImport } = props.actions;
  const { monitored } = props;
  return (
    <>
      {missing ? (
        <PrimaryAction
          phone={phone}
          icon={Search}
          label="Search missing"
          busy={search.isPending}
          onAct={() => search.mutate()}
        />
      ) : null}
      <HeaderButton
        {...(phone ? {} : { ref: manualImport.ref })}
        phone={phone}
        icon={Download}
        label="Manual import"
        onClick={manualImport.handleOpen}
      />
      {phone ? null : (
        <Button
          variant="outline"
          className={HEADER_ACTION}
          aria-pressed={monitored}
          disabled={monitor.isPending}
          onClick={() => monitor.mutate()}
        >
          {monitored ? <Check /> : <Eye />}
          {monitored ? "Monitored" : "Monitor"}
        </Button>
      )}
      <AlbumMenu
        className={phone ? PHONE_HEADER_ICON : HEADER_ICON}
        {...menuProps(props)}
        {...(phone ? { onMonitor: () => monitor.mutate() } : {})}
      />
    </>
  );
}

function AlbumAlerts({ actions }: { actions: AlbumActions }) {
  const { search, monitor, refresh } = actions;
  return (
    <ActionAlerts
      alerts={[
        { mutation: search, fallback: SEARCH_FAILED },
        { mutation: monitor, fallback: "Couldn't change whether it is monitored." },
        { mutation: refresh, fallback: "The rescan failed." },
      ]}
    />
  );
}
