import { Link, useSearchParams } from "react-router";
import { ChevronDown, Disc3 } from "lucide-react";

import type { AlbumView } from "@/lib/api";
import { dotJoin, formatCount } from "@/lib/format";
import { releaseTypeLabel, releaseYear, trackCountLabel } from "@/lib/musicMeta";
import { downloadProgressByAlbum } from "@/lib/queueProgress";
import { albumChip, notMonitored } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { cn } from "@/lib/utils";
import { SectionHeading } from "@/components/blocks/detail-header";
import { ListRow } from "@/components/blocks/list-row";
import { Artwork, type Thumb } from "@/components/primitives/artwork";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { EmptyState } from "@/components/primitives/empty-state";
import { StatusChip } from "@/components/primitives/status-chip";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { useQueueContext } from "@/routes/admin/queueSocket";
import type { ReleaseGroup, Shelves } from "@/routes/admin/artist/shelves";

const OPEN_PARAM = "open";
const OPEN_SEPARATOR = ",";

function coverThumb(album: AlbumView): Thumb {
  return { shape: "cover", src: album.cover_art_url ?? null, alt: "", fallback: "disc" };
}

/**
 * An artist's releases: the ones on disk and the wanted ones as cover cards, the rest as one
 * folded line per release type, whose open ones the address names (`?open=Single,Ep`).
 */
export function Releases({ artistName, shelves }: { artistName: string; shelves: Shelves }) {
  const { library, wanted, rest } = shelves;
  const alone = library.length === 0 && wanted.length === 0;
  if (alone && rest.length === 0) {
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
      <Covers title="In your library" albums={library} />
      <Covers title="Wanted" albums={wanted} />
      <Folds title={alone ? "Releases" : `More by ${artistName}`} groups={rest} />
    </>
  );
}

function Covers({ title, albums }: { title: string; albums: readonly AlbumView[] }) {
  const { items } = useQueueContext();
  if (albums.length === 0) {
    return null;
  }
  const progress = downloadProgressByAlbum(items ?? []);
  return (
    <section>
      <SectionHeading title={title} count={albums.length} grid />
      <ul className="grid grid-cols-2 gap-4 lg:grid-cols-[repeat(auto-fill,160px)] lg:gap-6">
        {albums.map((album) => (
          <ReleaseCard key={album.id} album={album} progress={progress.get(album.id) ?? null} />
        ))}
      </ul>
    </section>
  );
}

// An album held in part has its track count in the chip.
function cardLine(album: AlbumView): string {
  const { have_track_count: have, track_count: total } = album;
  const held = have === 0 ? null : have === total ? trackCountLabel(total) : notMonitored(album);
  return dotJoin([releaseYear(album.released_at), held]);
}

function ReleaseCard({ album, progress }: { album: AlbumView; progress: number | null }) {
  return (
    <li className="min-w-0">
      <Link
        to={titlePath("album", album.id)}
        className="block rounded-lg focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
      >
        <Artwork
          thumb={coverThumb(album)}
          size="w342"
          lazy
          className="aspect-square w-full rounded-lg bg-secondary"
          glyphClassName="size-2/5"
        />
        <span className="mt-2 line-clamp-2 text-body font-medium">{album.title}</span>
        <span className="block text-small text-muted-foreground empty:hidden">
          {cardLine(album)}
        </span>
        <StatusChip status={albumChip(album, { progress })} className="mt-2" />
      </Link>
    </li>
  );
}

function useOpenTypes(groups: readonly ReleaseGroup[]) {
  const [params, setParams] = useSearchParams();
  const named = (params.get(OPEN_PARAM) ?? "").split(OPEN_SEPARATOR);
  const open = new Set(groups.map(({ type }) => type).filter((type) => named.includes(type)));
  const setOpen = (type: string, opened: boolean) => {
    const next = new Set(open);
    if (opened) {
      next.add(type);
    } else {
      next.delete(type);
    }
    setParams(
      (current) => {
        const written = new URLSearchParams(current);
        if (next.size === 0) {
          written.delete(OPEN_PARAM);
        } else {
          written.set(OPEN_PARAM, [...next].join(OPEN_SEPARATOR));
        }
        return written;
      },
      { replace: true },
    );
  };
  return { open, setOpen };
}

function Folds({ title, groups }: { title: string; groups: readonly ReleaseGroup[] }) {
  const { open, setOpen } = useOpenTypes(groups);
  if (groups.length === 0) {
    return null;
  }
  const count = groups.reduce((sum, { albums }) => sum + albums.length, 0);
  return (
    <section>
      <SectionHeading title={title} count={count} />
      <div className={cn(CARD_SURFACE, "divide-y divide-border")}>
        {groups.map((group) => (
          <TypeFold
            key={group.type}
            group={group}
            open={open.has(group.type)}
            onOpenChange={(opened) => setOpen(group.type, opened)}
          />
        ))}
      </div>
    </section>
  );
}

function TypeFold({
  group: { type, albums },
  open,
  onOpenChange,
}: {
  group: ReleaseGroup;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  return (
    <Collapsible open={open} onOpenChange={onOpenChange}>
      <h3>
        <CollapsibleTrigger className="group flex min-h-14 w-full items-center gap-3 px-4 text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset">
          <span className="min-w-0 flex-1 truncate text-body-m font-medium lg:text-body">
            {releaseTypeLabel(type)}
          </span>{" "}
          <span className="text-body text-muted-foreground tabular-nums">
            {formatCount(albums.length)}
          </span>
          <ChevronDown
            className="size-4 shrink-0 text-muted-foreground transition-transform group-data-[state=open]:rotate-180"
            aria-hidden
          />
        </CollapsibleTrigger>
      </h3>
      <CollapsibleContent className="overflow-hidden">
        {/* The card draws the line under the last row. */}
        <ul className="-mb-px border-t border-border lg:grid lg:grid-cols-2 xl:grid-cols-3">
          {albums.map((album) => (
            <ListRow
              key={album.id}
              to={titlePath("album", album.id)}
              thumb={coverThumb(album)}
              title={album.title}
              line={[String(releaseYear(album.released_at) ?? "No year")]}
            />
          ))}
        </ul>
      </CollapsibleContent>
    </Collapsible>
  );
}
