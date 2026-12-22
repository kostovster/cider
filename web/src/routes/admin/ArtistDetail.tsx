import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Check, Ellipsis, Eye, MicVocal, Search, Trash2 } from "lucide-react";

import { api, type ArtistDetailView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { isMissing } from "@/lib/status";
import { invalidateLibrary } from "@/lib/ws";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import {
  ActionAlerts,
  DetailRoute,
  HEADER_ACTION,
  HEADER_ICON,
  PHONE_HEADER_ICON,
  PrimaryAction,
  SectionHeading,
} from "@/components/blocks/detail-header";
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
        actions={<ArtistActionRow actions={actions} monitored={artist.monitored} phone={false} />}
        phoneActions={<ArtistActionRow actions={actions} monitored={artist.monitored} phone />}
      />
      <ArtistAlerts actions={actions} />
      <Releases artistName={artist.name} shelves={shelves} />
      <About detail={detail} />
      <History detail={detail} />
      {actions.dialog}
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
    const albums = detail.albums;
    await deleteTitle({
      name: artist.name,
      noun: "artist",
      leaving: `${artist.name}, ${albums.length === 1 ? "its album" : `its ${albums.length} albums`} and their history leave cider.`,
      remove: (deleteFiles) => api.deleteArtist(artist.id, deleteFiles),
      leave: { to: "/admin/artists", titleKey: queryKeys.artist(artist.id), media: "music" },
    });
  };
  return { handleDelete, dialog };
}

function useArtistActions(detail: ArtistDetailView) {
  const artist = detail.artist;
  const queryClient = useQueryClient();
  const search = useSearchMissing({ kind: "artist", id: artist.id, title: artist.name });
  const monitor = useMutation({
    mutationFn: () => api.updateArtist(artist.id, { monitored: !artist.monitored }),
    onSuccess: () => void invalidateLibrary(queryClient, "music"),
  });
  const { handleDelete, dialog } = useDeleteArtist(detail);
  return { missing: detail.albums.some(isMissing), search, monitor, handleDelete, dialog };
}

type ArtistActions = ReturnType<typeof useArtistActions>;

function ArtistMenu({ className, onDelete }: { className: string; onDelete: () => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="outline" size="icon" className={className} aria-label="More actions">
          <Ellipsis />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuItem variant="destructive" onSelect={onDelete}>
          <Trash2 />
          Delete
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function ArtistActionRow({
  actions,
  monitored,
  phone,
}: {
  actions: ArtistActions;
  monitored: boolean;
  phone: boolean;
}) {
  const { search, monitor } = actions;
  const MonitorIcon = monitored ? Check : Eye;
  const label = monitored ? "Monitored" : "Monitor";
  const handleMonitor = () => monitor.mutate();
  const handleDelete = () => void actions.handleDelete();
  return (
    <>
      {actions.missing ? (
        <PrimaryAction
          phone={phone}
          icon={Search}
          label="Search missing"
          busy={search.isPending}
          onAct={() => search.mutate()}
        />
      ) : null}
      <Button
        variant="outline"
        {...(phone ? { size: "icon" as const, "aria-label": "Monitored" } : {})}
        className={phone ? PHONE_HEADER_ICON : HEADER_ACTION}
        aria-pressed={monitored}
        disabled={monitor.isPending}
        onClick={handleMonitor}
      >
        <MonitorIcon />
        {phone ? null : label}
      </Button>
      <ArtistMenu className={phone ? PHONE_HEADER_ICON : HEADER_ICON} onDelete={handleDelete} />
    </>
  );
}

function ArtistAlerts({ actions }: { actions: ArtistActions }) {
  const { search, monitor } = actions;
  return (
    <ActionAlerts
      alerts={[
        { mutation: search, fallback: SEARCH_FAILED },
        { mutation: monitor, fallback: "Couldn't change whether it is monitored." },
      ]}
    />
  );
}
