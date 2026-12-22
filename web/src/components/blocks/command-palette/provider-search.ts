import { useMemo } from "react";
import { useQuery } from "@tanstack/react-query";

import { api } from "@/lib/api";
import type {
  AlbumCandidateView,
  ArtistCandidateView,
  MovieCandidateView,
  SeriesCandidateView,
  SeriesView,
} from "@/lib/api";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { titlePath } from "@/lib/titlePath";
import type { AddPick } from "@/store/add-title";
import { caption, groupState, type ThumbKind } from "@/components/blocks/command-palette/hits";

export interface AddHit {
  key: string;
  kind: ThumbKind;
  title: string;
  caption: string;
  imageUrl: string | null;
  pick: AddPick;
  heldAt: string | null;
}

function movieHit(c: MovieCandidateView, held: ReadonlyMap<number, number>): AddHit {
  const id = held.get(c.tmdb_id);
  return {
    key: `add-movie:${c.tmdb_id}`,
    kind: "movie",
    title: c.title,
    caption: caption("Movie", c.year),
    imageUrl: c.poster_url ?? null,
    pick: { kind: "movie", candidate: c },
    heldAt: id === undefined ? null : titlePath("movie", id),
  };
}

function seriesHit(c: SeriesCandidateView, library: readonly SeriesView[]): AddHit {
  const held = library.find((s) => c.tmdb_id != null && s.tmdb_id === c.tmdb_id);
  return {
    key: `add-series:${c.tmdb_id ?? ""}:${c.title}`,
    kind: "series",
    title: c.title,
    caption: caption("Series", c.year),
    imageUrl: c.poster_url ?? null,
    pick: { kind: "series", candidate: c },
    heldAt: held ? titlePath("series", held.id) : null,
  };
}

function artistHit(c: ArtistCandidateView, held: ReadonlyMap<string, number>): AddHit {
  const id = held.get(c.mb_id);
  return {
    key: `add-artist:${c.mb_id}`,
    kind: "artist",
    title: c.name,
    caption: caption("Artist", c.disambiguation),
    imageUrl: null,
    pick: { kind: "artist", candidate: c },
    heldAt: id === undefined ? null : titlePath("artist", id),
  };
}

function albumHit(c: AlbumCandidateView): AddHit {
  return {
    key: `add-album:${c.mb_id}`,
    kind: "album",
    title: c.title,
    caption: caption("Album", c.artist_name, c.year),
    imageUrl: c.cover_art_url,
    pick: { kind: "artist", candidate: c },
    heldAt: null,
  };
}

// Asked for, TMDB answers beside the whole movie and series library, which
// matches its candidates by id whatever their titles.
export function useTmdbSearch(debounced: string, asked: boolean) {
  const movieCandidates = useQuery({ ...queries.movieLookup(debounced), enabled: asked });
  const seriesCandidates = useQuery({ ...queries.seriesLookup(debounced), enabled: asked });
  const allMovies = useQuery({
    queryKey: queryKeys.movies({}),
    queryFn: ({ signal }) => api.listMovies({}, signal),
    enabled: asked,
  });
  const allSeries = useQuery({
    queryKey: queryKeys.seriesList({}),
    queryFn: ({ signal }) => api.listSeries({}, signal),
    enabled: asked,
  });

  const hits = useMemo<AddHit[]>(() => {
    const heldMovies = new Map((allMovies.data ?? []).map((m) => [m.tmdb_id, m.id]));
    return [
      ...(movieCandidates.data ?? []).map((c) => movieHit(c, heldMovies)),
      ...(seriesCandidates.data ?? []).map((c) => seriesHit(c, allSeries.data ?? [])),
    ];
  }, [movieCandidates.data, seriesCandidates.data, allMovies.data, allSeries.data]);
  return { hits, ...groupState([movieCandidates, seriesCandidates, allMovies, allSeries]) };
}

export function useMusicbrainzSearch(debounced: string, asked: boolean) {
  const artistCandidates = useQuery({ ...queries.artistLookup(debounced), enabled: asked });
  const albumCandidates = useQuery({ ...queries.albumLookup(debounced), enabled: asked });
  const allArtists = useQuery({
    queryKey: queryKeys.artists({}),
    queryFn: ({ signal }) => api.listArtists({}, signal),
    enabled: asked,
  });

  const hits = useMemo<AddHit[]>(() => {
    const heldArtists = new Map(
      (allArtists.data ?? []).flatMap((a) => (a.mb_id ? [[a.mb_id, a.id] as const] : [])),
    );
    return [
      ...(artistCandidates.data ?? []).map((c) => artistHit(c, heldArtists)),
      ...(albumCandidates.data ?? []).map(albumHit),
    ];
  }, [artistCandidates.data, albumCandidates.data, allArtists.data]);
  return { hits, ...groupState([artistCandidates, albumCandidates, allArtists]) };
}
