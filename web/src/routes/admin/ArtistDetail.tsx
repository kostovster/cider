import { Download, Ellipsis, EyeOff, MicVocal, Search, Trash2 } from "lucide-react";

import { api, type ArtistDetailView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { albumCountLabel } from "@/lib/musicMeta";
import { queryKeys } from "@/lib/queryKeys";
import { isMissing } from "@/lib/status";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { usePlexLink } from "@/hooks/usePlexLink";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import {
  ActionAlerts,
  DetailRoute,
  HEADER_ICON,
  PHONE_HEADER_ICON,
  PrimaryAction,
  SectionHeading,
} from "@/components/blocks/detail-header";
import { PlexHeaderButton } from "@/components/blocks/plex-button";
import { ContentContainer } from "@/components/primitives/content-container";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ArtistHeader } from "@/routes/admin/artist/header";
import { Releases } from "@/routes/admin/artist/releases";
import { shelvesOf } from "@/routes/admin/artist/shelves";
import { useGetStudioAlbums } from "@/routes/admin/artist/useGetStudioAlbums";
import { useStopWatching } from "@/routes/admin/artist/useStopWatching";
import { lineEntry } from "@/routes/admin/music/history";
import { HistoryLines } from "@/routes/admin/music/history-lines";

/** The artist page: its header, the releases on disk first, the biography and its History. */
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
      back={{ label: "Back to music", to: "/admin/artists" }}
    >
      {(detail, id) => <ArtistPage key={id} detail={detail} />}
    </DetailRoute>
  );
}

function ArtistPage({ detail }: { detail: ArtistDetailView }) {
  const { artist } = detail;
  const shelves = shelvesOf(detail.albums);
  const actions = useArtistActions(detail);
  return (
    <ContentContainer>
      <ArtistHeader
        detail={detail}
        held={shelves.library.length}
        actions={<ArtistActionRow detail={detail} actions={actions} phone={false} />}
        phoneActions={<ArtistActionRow detail={detail} actions={actions} phone />}
      />
      <ArtistAlerts actions={actions} />
      <Releases artistName={artist.name} shelves={shelves} />
      <About detail={detail} />
      <History detail={detail} />
      {actions.dialogs}
    </ContentContainer>
  );
}

function About({ detail }: { detail: ArtistDetailView }) {
  if (!detail.bio) {
    return null;
  }
  return (
    <section>
      <SectionHeading title="About" />
      <p className="line-clamp-3 max-w-180 text-body-m whitespace-pre-line lg:text-body">
        {detail.bio}
      </p>
      {detail.bio_source_url ? (
        <p className="mt-1 text-small text-muted-foreground lg:mt-2">
          <a
            href={detail.bio_source_url}
            target="_blank"
            rel="noreferrer"
            className="font-medium text-link"
          >
            Read more
          </a>{" "}
          · From Wikipedia
        </p>
      ) : null}
    </section>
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
      leaveFor: "/admin/artists",
    });
  };
  return { handleDelete, dialog };
}

function useArtistActions(detail: ArtistDetailView) {
  const artist = detail.artist;
  const search = useSearchMissing({ kind: "artist", id: artist.id, title: artist.name });
  const onDisk = detail.albums.some((album) => album.have_track_count > 0);
  const plexListing = usePlexLink({ kind: "artist", id: artist.id, onDisk });
  const stopWatching = useStopWatching(artist.id);
  const studioAlbums = useGetStudioAlbums(artist);
  const { handleDelete, dialog } = useDeleteArtist(detail);
  return {
    search,
    plexListing,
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

interface ActionRowProps {
  detail: ArtistDetailView;
  actions: ArtistActions;
  phone: boolean;
}

function ArtistMenu({ detail, actions, phone }: ActionRowProps) {
  const { stopWatching, studioAlbums, handleDelete } = actions;
  const watched = detail.artist.monitored_album_count;
  const lacking = detail.studio_albums_lacking;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant="outline"
          size="icon"
          className={phone ? PHONE_HEADER_ICON : HEADER_ICON}
          aria-label="More actions"
        >
          <Ellipsis />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {watched > 0 ? (
          <DropdownMenuItem
            disabled={stopWatching.isPending}
            onSelect={() => stopWatching.mutate()}
          >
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
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function ArtistActionRow(props: ActionRowProps) {
  const { detail, actions, phone } = props;
  const { search, plexListing } = actions;
  return (
    <>
      {detail.albums.some(isMissing) ? (
        <PrimaryAction
          phone={phone}
          icon={Search}
          label="Search missing"
          busy={search.isPending}
          onAct={() => search.mutate()}
        />
      ) : null}
      <PlexHeaderButton phone={phone} kind="artist" listing={plexListing} />
      <ArtistMenu {...props} />
    </>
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
