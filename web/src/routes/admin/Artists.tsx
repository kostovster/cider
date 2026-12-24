import { useMemo } from "react";
import { MicVocal } from "lucide-react";

import { api, isLibraryOff, type ArtistView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { downloadProgressByArtist } from "@/lib/queueProgress";
import type { MusicLens } from "@/lib/titlePath";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useLibraryList, type LibraryList } from "@/hooks/useLibraryList";
import { useMissingSearch, type MissingSearch } from "@/hooks/useMissingSearch";
import {
  LibraryControls,
  LibraryFirstRun,
  LibraryHeader,
  LibraryListState,
  ZeroResults,
} from "@/components/blocks/library-controls";
import { LibraryOffPage } from "@/components/blocks/library-off";
import { ContentContainer } from "@/components/primitives/content-container";
import { useQueueContext } from "@/routes/admin/queueSocket";
import { ArtistList } from "@/routes/admin/music/artist-list";
import {
  ARTIST_LENSES,
  artistNames,
  sortArtists,
  sortByMissing,
} from "@/routes/admin/music/music-list";
import { SearchAllButton, SearchAllStatus } from "@/routes/admin/music/search-all";

function missingAlbumCount(artists: readonly ArtistView[]): number {
  return artists.reduce((sum, artist) => sum + artist.missing_albums.length, 0);
}

function subtitle(artists: readonly ArtistView[]): string {
  const missing = missingAlbumCount(artists);
  if (missing === 0) {
    return "No monitored album is missing tracks";
  }
  const across = artists.filter((artist) => artist.missing_albums.length > 0).length;
  return `${formatCountOf(missing, {
    one: "monitored album",
    many: "monitored albums",
  })} missing tracks across ${formatCountOf(across, { one: "artist", many: "artists" })}`;
}

function ArtistsBody({
  list,
  layout,
}: {
  list: LibraryList<ArtistView, MusicLens>;
  layout: Layout;
}) {
  const queue = useQueueContext();
  const progressByArtist = useMemo(() => downloadProgressByArtist(queue ?? []), [queue]);
  const missingLens = list.lens === "missing";
  const artists = useMemo(
    () => (missingLens ? sortByMissing(list.visible) : sortArtists(list.visible)),
    [missingLens, list.visible],
  );
  return (
    <>
      <LibraryControls list={list} placeholder="Search artists" />
      <LibraryListState
        query={list.query}
        libraryEmpty={(list.query.data ?? []).length === 0}
        noun="artists"
        firstRun={
          <LibraryFirstRun
            icon={MicVocal}
            kind="artist"
            title="No artists yet"
            description="Add your first artist and cider will monitor, grab, and import their albums."
            addLabel="Add artist"
          />
        }
      >
        {artists.length === 0 ? (
          <ZeroResults icon={MicVocal} kind="artist" list={list} />
        ) : (
          <ArtistList
            artists={artists}
            missingLens={missingLens}
            layout={layout}
            progressByArtist={progressByArtist}
          />
        )}
      </LibraryListState>
    </>
  );
}

function MusicHeader({
  layout,
  artists,
  missingLens,
  missingSearch,
}: {
  layout: Layout;
  artists: readonly ArtistView[] | undefined;
  missingLens: boolean;
  missingSearch: MissingSearch;
}) {
  // Search all runs on every missing album, whatever the search box narrows the list to.
  const missingTotal = missingAlbumCount(artists ?? []);
  return (
    <LibraryHeader
      layout={layout}
      title="Music"
      kind="artist"
      addLabel="Add artist"
      description={
        artists === undefined ? undefined : (
          <>
            {subtitle(artists)}
            <SearchAllStatus search={missingSearch} />
          </>
        )
      }
      actions={
        missingLens && missingTotal > 0 ? (
          <SearchAllButton search={missingSearch} missing={missingTotal} />
        ) : undefined
      }
    />
  );
}

/** Music: the artists with their lenses, Missing the ones missing an album, most first. */
export function Artists() {
  const layout = useLayout();
  const artists = useLibraryList({
    queryKey: queryKeys.artists(),
    queryFn: (signal) => api.listArtists(signal),
    lenses: ARTIST_LENSES,
    nameOf: artistNames,
  });
  const missingSearch = useMissingSearch();

  if (isLibraryOff(artists.query.error)) {
    return <LibraryOffPage media="music" />;
  }
  return (
    <ContentContainer>
      <MusicHeader
        layout={layout}
        artists={artists.query.data}
        missingLens={artists.lens === "missing"}
        missingSearch={missingSearch}
      />
      <ArtistsBody list={artists} layout={layout} />
    </ContentContainer>
  );
}
