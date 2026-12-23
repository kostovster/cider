import { Fragment, type ReactNode } from "react";
import { Link } from "react-router";

import type { AlbumView, ArtistDetailView } from "@/lib/api";
import { formatCountOf, upperFirst, wholePercent } from "@/lib/format";
import { artistInitial, newReleasesLine, trackCountLabel } from "@/lib/musicMeta";
import { downloadProgressByArtist } from "@/lib/queueProgress";
import { isMissing, shelfChip } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { useLayout } from "@/hooks/useLayout";
import { DetailHeader } from "@/components/blocks/detail-header";
import { StatusChip } from "@/components/primitives/status-chip";
import { useQueueContext } from "@/routes/admin/queueSocket";

function AlbumLink({ album }: { album: AlbumView }) {
  return (
    <Link to={titlePath("album", album.id)} className="font-medium text-link">
      {album.title}
    </Link>
  );
}

function missingClause(albums: readonly AlbumView[]): ReactNode {
  const [first, second, ...more] = albums.filter(isMissing);
  if (first === undefined) {
    return null;
  }
  if (second === undefined) {
    return (
      <>
        <AlbumLink album={first} /> is missing{" "}
        {trackCountLabel(first.track_count - first.have_track_count)}
      </>
    );
  }
  return more.length === 0 ? (
    <>
      <AlbumLink album={first} /> and <AlbumLink album={second} /> are missing tracks
    </>
  ) : (
    `${formatCountOf(more.length + 2, { one: "release", many: "releases" })} are missing tracks`
  );
}

function Sentence({ clauses }: { clauses: readonly ReactNode[] }) {
  return clauses.map((clause, i) => (
    <Fragment key={i}>
      {i === 0 ? null : " · "}
      {clause}
    </Fragment>
  ));
}

/**
 * The artist page's header: what a new release of the artist brings, how many of the
 * releases are on disk (`held`), and which of them miss tracks or download.
 */
export function ArtistHeader({
  detail,
  held,
  actions,
  phoneActions,
}: {
  detail: ArtistDetailView;
  held: number;
  actions: ReactNode;
  phoneActions: ReactNode;
}) {
  const { artist, albums } = detail;
  const { items } = useQueueContext();
  const phone = useLayout() === "phone";
  const progress = downloadProgressByArtist(items ?? []).get(artist.id);
  const missing = missingClause(albums);
  const percent = progress === undefined ? null : `downloading ${wholePercent(progress)}%`;
  // On the phone the download alone begins its line.
  const downloading = percent && phone && missing === null ? upperFirst(percent) : percent;
  const shelf = shelfChip(held);
  const news = [missing, downloading].filter((clause) => clause !== null);
  return (
    <DetailHeader
      art={{
        shape: "round",
        src: detail.image_url ?? null,
        alt: "",
        fallback: { initials: artistInitial(artist.name) },
      }}
      title={artist.name}
      meta={newReleasesLine(detail.new_release_types)}
      state={{
        sentence: <Sentence clauses={[shelf.word, ...news]} />,
        phone: <StatusChip status={shelf} />,
        ...(phone && news.length > 0 ? { detail: <Sentence clauses={news} /> } : {}),
      }}
      actions={actions}
      phoneActions={phoneActions}
      back={{ label: "Music", to: "/admin/artists" }}
    />
  );
}
