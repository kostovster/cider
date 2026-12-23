import { Fragment, type ComponentProps, type ReactNode } from "react";
import { Link } from "react-router";

import type { AlbumView, ArtistDetailView } from "@/lib/api";
import { formatCountOf, upperFirst, wholePercent } from "@/lib/format";
import { artistInitial, newReleasesLine, trackCountLabel } from "@/lib/musicMeta";
import { downloadProgressByArtist } from "@/lib/queueProgress";
import { isMissing } from "@/lib/status/library";
import { listPath, titlePath } from "@/lib/titlePath";
import { DetailHeader } from "@/components/blocks/detail-header";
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
 * The artist page's header: what a new release of the artist brings, which releases miss
 * tracks or download, and the biography. With nothing on disk (`held`) it says so.
 */
export function ArtistHeader({
  detail,
  held,
  ...slots
}: { detail: ArtistDetailView; held: number } & Pick<
  ComponentProps<typeof DetailHeader>,
  "menu" | "actions" | "phoneActions" | "alerts"
>) {
  const { artist, albums } = detail;
  const items = useQueueContext();
  const progress = downloadProgressByArtist(items ?? []).get(artist.id);
  const news = [held === 0 ? "Nothing in your library yet" : null, missingClause(albums)].filter(
    (clause) => clause !== null,
  );
  if (progress !== undefined) {
    const downloading = `downloading ${wholePercent(progress)}%`;
    news.push(news.length === 0 ? upperFirst(downloading) : downloading);
  }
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
      state={{ sentence: news.length > 0 ? <Sentence clauses={news} /> : null }}
      about={{
        text: detail.bio,
        source: detail.bio_source_url
          ? { name: "Wikipedia", url: detail.bio_source_url }
          : undefined,
      }}
      back={{ label: "Music", to: listPath("artist") }}
      {...slots}
    />
  );
}
