import { useMemo } from "react";
import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { MicVocal } from "lucide-react";

import { api, type AlbumListItemView, type ArtistView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { downloadProgressByArtist } from "@/lib/queueProgress";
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
import { ContentContainer } from "@/components/primitives/content-container";
import { useQueueContext } from "@/routes/admin/queueSocket";
import { ArtistList } from "@/routes/admin/music/artist-list";
import {
  artistLenses,
  artistMatches,
  isMissing,
  missingByArtist,
  sortArtists,
  sortByMissing,
  type MusicLens,
} from "@/routes/admin/music/music-list";
import { SearchAllButton, SearchAllStatus } from "@/routes/admin/music/search-all";

function subtitle(albums: readonly AlbumListItemView[]): string {
  const missing = albums.filter(isMissing);
  if (missing.length === 0) {
    return "No monitored album is missing tracks";
  }
  const artists = new Set(missing.map((album) => album.artist_id)).size;
  return `${formatCountOf(missing.length, {
    one: "monitored album",
    many: "monitored albums",
  })} missing tracks across ${formatCountOf(artists, { one: "artist", many: "artists" })}`;
}

function ArtistsBody({
  list,
  albums,
  missing,
  layout,
  onClear,
}: {
  list: LibraryList<ArtistView, MusicLens>;
  albums: UseQueryResult<AlbumListItemView[]>;
  missing: ReadonlyMap<number, number>;
  layout: Layout;
  onClear: () => void;
}) {
  const { items: queue } = useQueueContext();
  const progressByArtist = useMemo(() => downloadProgressByArtist(queue ?? []), [queue]);
  const missingLens = list.lens === "missing";
  const artists = useMemo(
    () => (missingLens ? sortByMissing(list.visible, missing) : sortArtists(list.visible)),
    [missingLens, list.visible, missing],
  );
  const rows =
    artists.length === 0 ? (
      <ZeroResults icon={MicVocal} noun="artists" onClear={onClear} />
    ) : (
      <ArtistList
        artists={artists}
        byLetter={!missingLens}
        layout={layout}
        missingByArtist={missing}
        progressByArtist={progressByArtist}
      />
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
        {missingLens ? (
          // Missing reads the albums: until they load, it cannot say who misses one.
          <LibraryListState query={albums} libraryEmpty={false} noun="albums" firstRun={null}>
            {rows}
          </LibraryListState>
        ) : (
          rows
        )}
      </LibraryListState>
    </>
  );
}

function MusicHeader({
  layout,
  albums,
  missingLens,
  missingSearch,
}: {
  layout: Layout;
  albums: readonly AlbumListItemView[] | undefined;
  missingLens: boolean;
  missingSearch: MissingSearch;
}) {
  // Search all runs on every missing album, whatever the search box narrows the list to.
  const missingTotal = (albums ?? []).filter(isMissing).length;
  return (
    <LibraryHeader
      layout={layout}
      title="Music"
      kind="artist"
      addLabel="Add artist"
      description={
        albums === undefined ? undefined : (
          <>
            {subtitle(albums)}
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
  const albums = useQuery({
    queryKey: queryKeys.albums({}),
    queryFn: ({ signal }) => api.listAlbums({}, signal),
  });
  const missing = useMemo(() => missingByArtist(albums.data ?? []), [albums.data]);
  const lenses = useMemo(() => artistLenses(missing), [missing]);
  const loaded = useLibraryList({
    queryKey: queryKeys.artists({}),
    queryFn: (signal) => api.listArtists({}, signal),
    lenses,
    matches: artistMatches,
  });
  // Missing counts from the albums: until they answer, its count is unknown, not 0.
  const artists: LibraryList<ArtistView, MusicLens> =
    albums.data === undefined
      ? {
          ...loaded,
          chips: loaded.chips.map((chip) =>
            chip.value === "missing" ? { ...chip, count: null } : chip,
          ),
        }
      : loaded;
  const missingSearch = useMissingSearch();

  return (
    <ContentContainer>
      <MusicHeader
        layout={layout}
        albums={albums.data}
        missingLens={artists.lens === "missing"}
        missingSearch={missingSearch}
      />
      <ArtistsBody
        list={artists}
        albums={albums}
        missing={missing}
        layout={layout}
        onClear={artists.clear}
      />
    </ContentContainer>
  );
}
