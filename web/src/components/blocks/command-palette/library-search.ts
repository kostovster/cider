import { useMemo } from "react";
import { useQuery } from "@tanstack/react-query";

import { api, isLibraryOff } from "@/lib/api";
import type { AlbumListItemView, ArtistView, MovieView, SeriesView } from "@/lib/api";
import { releaseYear } from "@/lib/musicMeta";
import { queryKeys } from "@/lib/queryKeys";
import { albumChip, artistChip, movieChip, seriesChip, type ChipStatus } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { caption, groupState, type ThumbKind } from "@/components/blocks/command-palette/hits";

const ALBUM_HITS = 8;

interface LibraryHit {
  key: string;
  kind: ThumbKind;
  href: string;
  title: string;
  caption: string;
  imageUrl: string | null;
  chip: ChipStatus | null;
}

function fromMovie(m: MovieView): LibraryHit {
  return {
    key: `movie:${m.id}`,
    kind: "movie",
    href: titlePath("movie", m.id),
    title: m.title,
    caption: caption("Movie", m.year),
    imageUrl: m.poster_url ?? null,
    chip: movieChip(m),
  };
}

function fromSeries(s: SeriesView): LibraryHit {
  return {
    key: `series:${s.id}`,
    kind: "series",
    href: titlePath("series", s.id),
    title: s.title,
    caption: caption("Series", s.year),
    imageUrl: s.poster_url ?? null,
    chip: seriesChip(s, { progress: null }),
  };
}

function fromArtist(a: ArtistView): LibraryHit {
  return {
    key: `artist:${a.id}`,
    kind: "artist",
    href: titlePath("artist", a.id),
    title: a.name,
    caption: "Artist",
    imageUrl: a.image_url ?? null,
    chip: artistChip(a, { progress: null }),
  };
}

function fromAlbum(a: AlbumListItemView): LibraryHit {
  return {
    key: `album:${a.id}`,
    kind: "album",
    href: titlePath("album", a.id),
    title: a.title,
    caption: caption("Album", a.artist_name, releaseYear(a.released_at)),
    imageUrl: a.cover_art_url ?? null,
    chip: albumChip(a, { progress: null }),
  };
}

// `GET /api/artists` answers library-off while no MusicBrainz contact email is set:
// a library without music, not a failed search. `null` marks it.
function nullWhenMusicDisabled(error: unknown): null {
  if (isLibraryOff(error)) {
    return null;
  }
  throw error;
}

export function useLibrarySearch(debounced: string, active: boolean) {
  const libraryMovies = useQuery({
    queryKey: queryKeys.paletteLibraryMovies(debounced),
    queryFn: ({ signal }) => api.listMovies({ title: debounced }, signal),
    enabled: active,
  });
  const librarySeries = useQuery({
    queryKey: queryKeys.paletteLibrarySeries(debounced),
    queryFn: ({ signal }) => api.listSeries({ q: debounced }, signal),
    enabled: active,
  });
  const libraryArtists = useQuery({
    queryKey: queryKeys.paletteLibraryArtists(debounced),
    queryFn: ({ signal }) => api.listArtists({ q: debounced }, signal).catch(nullWhenMusicDisabled),
    enabled: active,
  });
  const libraryAlbums = useQuery({
    queryKey: queryKeys.paletteLibraryAlbums(debounced),
    queryFn: ({ signal }) => api.listAlbums({ q: debounced, limit: ALBUM_HITS }, signal),
    enabled: active,
  });

  const libraryHits = useMemo<LibraryHit[]>(
    () => [
      ...(libraryMovies.data ?? []).map(fromMovie),
      ...(librarySeries.data ?? []).map(fromSeries),
      ...(libraryArtists.data ?? []).map(fromArtist),
      ...(libraryAlbums.data ?? []).map(fromAlbum),
    ],
    [libraryMovies.data, librarySeries.data, libraryArtists.data, libraryAlbums.data],
  );
  const group = groupState([libraryMovies, librarySeries, libraryArtists, libraryAlbums]);
  return {
    libraryHits,
    libraryLoading: active && group.loading,
    libraryError: group.error !== null,
    musicDisabled: libraryArtists.data === null,
    retry: group.retry,
  };
}
