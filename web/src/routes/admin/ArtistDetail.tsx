import { Fragment, type ReactNode } from "react";
import { Link } from "react-router";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Check, Disc3, Ellipsis, Eye, MicVocal, Trash2 } from "lucide-react";

import { api, type AlbumView, type ArtistDetailView } from "@/lib/api";
import { formatCountOf, wholePercent } from "@/lib/format";
import {
  RELEASE_TYPES,
  artistInitial,
  releaseTypeLabel,
  releaseYear,
  trackCountLabel,
} from "@/lib/musicMeta";
import { downloadProgressByArtist } from "@/lib/queueProgress";
import { queryKeys } from "@/lib/queryKeys";
import { albumChip, libraryChip } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { invalidateLibrary } from "@/lib/ws";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import {
  ActionAlerts,
  DetailHeader,
  DetailRoute,
  HEADER_ACTION,
  HEADER_ICON,
  PHONE_HEADER_ACTION,
  PHONE_HEADER_ICON,
  SearchMissingButton,
  SectionHeading,
} from "@/components/blocks/detail-header";
import { Artwork } from "@/components/primitives/artwork";
import { ContentContainer } from "@/components/primitives/content-container";
import { EmptyState } from "@/components/primitives/empty-state";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useQueueContext } from "@/routes/admin/queueSocket";
import { lineEntry } from "@/routes/admin/music/history";
import { HistoryLines } from "@/routes/admin/music/history-lines";
import { isMissing } from "@/routes/admin/music/music-list";

/**
 * The artist page: its header, the discography grouped by release type, the biography and its
 * History.
 */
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

function releasesLabel(count: number): string {
  return formatCountOf(count, { one: "release", many: "releases" });
}

function ArtistPage({ detail }: { detail: ArtistDetailView }) {
  const artist = detail.artist;
  const { items } = useQueueContext();
  const progress = downloadProgressByArtist(items ?? []).get(artist.id);
  const actions = useArtistActions(detail);
  const complete = `${detail.complete_album_count} of ${artist.album_count} complete`;
  return (
    <ContentContainer>
      <DetailHeader
        art={{
          shape: "round",
          src: detail.image_url ?? null,
          alt: "",
          fallback: { initials: artistInitial(artist.name) },
        }}
        title={artist.name}
        meta={`${releasesLabel(artist.album_count)} · ${artist.monitored ? "Monitored" : "Unmonitored"}`}
        state={{
          sentence: <ArtistSentence detail={detail} complete={complete} progress={progress} />,
          phone: (
            <StatusChip
              status={libraryChip(artist.state, { word: complete, progress: progress ?? null })}
            />
          ),
        }}
        actions={<ArtistActionRow actions={actions} monitored={artist.monitored} phone={false} />}
        phoneActions={<ArtistActionRow actions={actions} monitored={artist.monitored} phone />}
        back={{ label: "Music", to: "/admin/artists" }}
      />
      <ArtistAlerts actions={actions} />
      <Discography albums={detail.albums} />
      <About detail={detail} />
      <History detail={detail} />
      {actions.dialog}
    </ContentContainer>
  );
}

function missingTracks(album: AlbumView): string {
  const missing = album.track_count - album.have_track_count;
  return `missing ${trackCountLabel(missing)}`;
}

function AlbumLink({ album }: { album: AlbumView }) {
  return (
    <Link to={titlePath("album", album.id)} className="font-medium text-link">
      {album.title}
    </Link>
  );
}

function ArtistSentence({
  detail,
  complete,
  progress,
}: {
  detail: ArtistDetailView;
  complete: string;
  progress: number | undefined;
}) {
  const incomplete = detail.albums.filter(isMissing);
  const [first, second] = incomplete;
  let clause: ReactNode = null;
  if (incomplete.length === 1 && first !== undefined) {
    clause = (
      <>
        <AlbumLink album={first} /> is {missingTracks(first)}
      </>
    );
  } else if (incomplete.length === 2 && first !== undefined && second !== undefined) {
    clause = (
      <>
        <AlbumLink album={first} /> and <AlbumLink album={second} /> are missing tracks
      </>
    );
  } else if (incomplete.length > 2) {
    clause = `${releasesLabel(incomplete.length)} are missing tracks`;
  }
  const downloading = progress === undefined ? null : ` · downloading ${wholePercent(progress)}%`;
  return (
    <>
      {complete}
      {clause === null ? null : <> · {clause}</>}
      {downloading}
    </>
  );
}

function byReleaseType(albums: readonly AlbumView[]): { type: string; albums: AlbumView[] }[] {
  const known: readonly string[] = RELEASE_TYPES;
  const types = [
    ...RELEASE_TYPES,
    ...new Set(albums.map((album) => album.release_type).filter((type) => !known.includes(type))),
  ];
  const oldestFirst = [...albums].sort(
    (a, b) =>
      (releaseYear(a.released_at) ?? Number.POSITIVE_INFINITY) -
        (releaseYear(b.released_at) ?? Number.POSITIVE_INFINITY) || a.title.localeCompare(b.title),
  );
  return types
    .map((type) => ({ type, albums: oldestFirst.filter((album) => album.release_type === type) }))
    .filter((group) => group.albums.length > 0);
}

function Discography({ albums }: { albums: readonly AlbumView[] }) {
  const groups = byReleaseType(albums);
  if (groups.length === 0) {
    return (
      <EmptyState
        icon={Disc3}
        title="No albums yet"
        description="This artist has no albums yet."
        className="mt-8"
      />
    );
  }
  return (
    <>
      {groups.map((group) => (
        <Fragment key={group.type}>
          <SectionHeading title={releaseTypeLabel(group.type)} count={group.albums.length} grid />
          <ul className="grid grid-cols-2 gap-4 lg:grid-cols-[repeat(auto-fill,160px)] lg:gap-6">
            {group.albums.map((album) => (
              <ReleaseCard key={album.id} album={album} />
            ))}
          </ul>
        </Fragment>
      ))}
    </>
  );
}

function ReleaseCard({ album }: { album: AlbumView }) {
  const year = releaseYear(album.released_at);
  const meta = trackCountLabel(album.track_count);
  return (
    <li className="min-w-0">
      <Link
        to={titlePath("album", album.id)}
        className="block rounded-lg focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
      >
        <Artwork
          thumb={{ shape: "cover", src: album.cover_art_url ?? null, alt: "", fallback: "disc" }}
          size="w342"
          lazy
          className="aspect-square w-full rounded-lg bg-secondary"
          glyphClassName="size-2/5"
        />
        <span className="mt-2 line-clamp-2 text-body font-medium">{album.title}</span>
        <span className="block text-small text-muted-foreground">
          {year === null ? meta : `${year} · ${meta}`}
        </span>
        <StatusChip status={albumChip(album)} className="mt-2" />
      </Link>
    </li>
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
  const search = useSearchMissing({ kind: "artist", id: artist.id });
  const monitor = useMutation({
    mutationFn: () => api.updateArtist(artist.id, { monitored: !artist.monitored }),
    onSuccess: () => void invalidateLibrary(queryClient, "music"),
  });
  const { handleDelete, dialog } = useDeleteArtist(detail);
  return { search, monitor, handleDelete, dialog };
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
  const handleSearch = () => search.mutate();
  const handleMonitor = () => monitor.mutate();
  const handleDelete = () => void actions.handleDelete();
  return (
    <>
      <SearchMissingButton
        className={phone ? PHONE_HEADER_ACTION : HEADER_ACTION}
        busy={search.isPending}
        onSearch={handleSearch}
      />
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
