import { Download, EyeOff, MicVocal, Search, Trash2 } from "lucide-react";

import { api, type ArtistDetailView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { albumCountLabel } from "@/lib/musicMeta";
import { queryKeys } from "@/lib/queryKeys";
import { isMissing } from "@/lib/status/library";
import { listPath } from "@/lib/titlePath";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import {
  ActionAlerts,
  DetailRoute,
  HeaderMenu,
  PrimaryAction,
  SectionHeading,
} from "@/components/blocks/detail-header";
import { ContentContainer } from "@/components/primitives/content-container";
import { DropdownMenuItem } from "@/components/ui/dropdown-menu";
import { ArtistHeader } from "@/routes/admin/artist/header";
import { Releases } from "@/routes/admin/artist/releases";
import { shelvesOf } from "@/routes/admin/artist/shelves";
import { useGetStudioAlbums } from "@/routes/admin/artist/useGetStudioAlbums";
import { useStopWatching } from "@/routes/admin/artist/useStopWatching";
import { lineEntry } from "@/routes/admin/music/history";
import { HistoryLines } from "@/routes/admin/music/history-lines";

/** The artist page: its header with the biography, the releases on disk first, and its History. */
export function ArtistDetail() {
  return (
    <DetailRoute
      read={(id) => ({
        queryKey: queryKeys.artist(id),
        queryFn: ({ signal }) => api.getArtist(id, signal),
      })}
      shape="round"
      noun="artist"
      icon={MicVocal}
      back={{ label: "Back to music", to: listPath("artist") }}
    >
      {(detail, id) => <ArtistPage key={id} detail={detail} />}
    </DetailRoute>
  );
}

function ArtistPage({ detail }: { detail: ArtistDetailView }) {
  const { artist } = detail;
  const shelves = shelvesOf(detail.albums);
  const actions = useArtistActions(detail);
  const searchMissing = (phone: boolean) =>
    detail.albums.some(isMissing) ? (
      <PrimaryAction
        phone={phone}
        icon={Search}
        label="Search missing"
        busy={actions.search.isPending}
        onAct={() => actions.search.mutate()}
      />
    ) : null;
  return (
    <ContentContainer>
      <ArtistHeader
        detail={detail}
        held={shelves.library.length}
        menu={<ArtistMenu detail={detail} actions={actions} />}
        actions={searchMissing(false)}
        phoneActions={searchMissing(true)}
        alerts={<ArtistAlerts actions={actions} />}
      />
      <Releases artistName={artist.name} shelves={shelves} />
      <History detail={detail} />
      {actions.dialogs}
    </ContentContainer>
  );
}

function History({ detail }: { detail: ArtistDetailView }) {
  const albums = new Map(detail.albums.map((album) => [album.id, album]));
  const entries = detail.history.map((line) => lineEntry(line, albums.get(line.album_id) ?? null));
  return (
    <section>
      <SectionHeading title="History" />
      <HistoryLines
        entries={entries}
        empty="Nothing has been grabbed or imported for this artist yet."
      />
    </section>
  );
}

function useDeleteArtist(detail: ArtistDetailView) {
  const artist = detail.artist;
  const { deleteTitle, dialog } = useDeleteTitle();
  const handleDelete = async () => {
    const releases = detail.albums.length;
    await deleteTitle({
      name: artist.name,
      kind: "artist",
      id: artist.id,
      leaving: `${artist.name}, ${releases === 1 ? "its release" : `its ${formatCount(releases)} releases`} and their history leave cider.`,
      remove: (deleteFiles) => api.deleteArtist(artist.id, deleteFiles),
      leaveFor: listPath("artist"),
    });
  };
  return { handleDelete, dialog };
}

function useArtistActions(detail: ArtistDetailView) {
  const artist = detail.artist;
  const search = useSearchMissing({ kind: "artist", id: artist.id, title: artist.name });
  const stopWatching = useStopWatching(artist.id);
  const studioAlbums = useGetStudioAlbums(artist);
  const { handleDelete, dialog } = useDeleteArtist(detail);
  return {
    search,
    stopWatching,
    studioAlbums,
    handleDelete,
    dialogs: (
      <>
        {dialog}
        {studioAlbums.dialog}
      </>
    ),
  };
}

type ArtistActions = ReturnType<typeof useArtistActions>;

function ArtistMenu({ detail, actions }: { detail: ArtistDetailView; actions: ArtistActions }) {
  const { stopWatching, studioAlbums, handleDelete } = actions;
  const watched = detail.artist.monitored_album_count;
  const lacking = detail.studio_albums_lacking;
  return (
    <HeaderMenu label="More actions">
      {watched > 0 ? (
        <DropdownMenuItem disabled={stopWatching.isPending} onSelect={() => stopWatching.mutate()}>
          <EyeOff />
          Stop watching {albumCountLabel(watched)}
        </DropdownMenuItem>
      ) : null}
      {lacking > 0 ? (
        <DropdownMenuItem onSelect={() => studioAlbums.getAll.mutate()}>
          <Download />
          Get all studio albums ({formatCount(lacking)} more)
        </DropdownMenuItem>
      ) : null}
      {/* handleDelete settles its own failures in the delete dialog. */}
      <DropdownMenuItem variant="destructive" onSelect={() => void handleDelete()}>
        <Trash2 />
        Delete artist
      </DropdownMenuItem>
    </HeaderMenu>
  );
}

function ArtistAlerts({ actions }: { actions: ArtistActions }) {
  return (
    <ActionAlerts
      alerts={[
        { mutation: actions.search, fallback: SEARCH_FAILED },
        { mutation: actions.stopWatching, fallback: "Couldn't stop watching the albums." },
        {
          mutation: actions.studioAlbums.getAll,
          fallback: "Couldn't read which studio albums are left to get.",
        },
      ]}
    />
  );
}
