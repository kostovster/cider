import type { QueryClient } from "@tanstack/react-query";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";
import { http, HttpResponse } from "msw";

import type {
  AlbumCandidateView,
  ArtistCandidateView,
  MetadataProfileView,
  MovieCandidateView,
  QualityProfileView,
  RootFolderView,
  SeriesCandidateView,
} from "@/lib/api";
import { METADATA_PROFILE, QUALITY_PROFILE, ROOT_FOLDER } from "@/test/fixtures";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { server } from "@/test/server";
import { Location } from "@/test/where";
import { AddTitleModalHost } from "@/components/blocks/add-title-modal-host";
import { useUiStore } from "@/store";
import type { AddTitleModalState } from "@/store/add-title";

export const MOVIES_FOLDER: RootFolderView = { ...ROOT_FOLDER, state: "ready" };
export const TV_FOLDER: RootFolderView = {
  ...MOVIES_FOLDER,
  id: 2,
  media_type: "tv",
  path: "/mnt/media/tv",
};
export const MUSIC_FOLDER: RootFolderView = {
  ...MOVIES_FOLDER,
  id: 3,
  media_type: "music",
  path: "/mnt/media/music",
};
export const TV_PROFILE: QualityProfileView = {
  ...QUALITY_PROFILE,
  id: 2,
  media_type: "tv",
  name: "HD TV",
};
export const MUSIC_PROFILE: QualityProfileView = {
  ...QUALITY_PROFILE,
  id: 3,
  language: "any",
  media_type: "music",
  name: "Lossless",
};
export const ALBUMS_ONLY: MetadataProfileView = {
  ...METADATA_PROFILE,
  allowed_release_types: ["Album"],
  id: 4,
  is_default: true,
  kind: "AlbumsOnly",
  name: "Albums only",
};

/** One folder and one profile a library, two album types, unless told otherwise. */
export function stubLists({
  folders = [MOVIES_FOLDER, TV_FOLDER, MUSIC_FOLDER],
  profiles = [QUALITY_PROFILE, TV_PROFILE, MUSIC_PROFILE],
  albumTypes = [METADATA_PROFILE, ALBUMS_ONLY],
}: {
  folders?: RootFolderView[];
  profiles?: QualityProfileView[];
  albumTypes?: MetadataProfileView[];
} = {}) {
  server.use(
    http.get("/api/root-folders", () => HttpResponse.json(folders)),
    http.get("/api/quality-profiles", () => HttpResponse.json(profiles)),
    http.get("/api/metadata-profiles", () => HttpResponse.json(albumTypes)),
  );
}

export const DUNE: MovieCandidateView = {
  overview: "Paul Atreides unites with the Fremen.",
  poster_url: "https://img.example/dune2.jpg",
  title: "Dune: Part Two",
  tmdb_id: 693_134,
  year: 2024,
  library: null,
};
export const SEVERANCE: SeriesCandidateView = {
  overview: "Innies and outies.",
  poster_url: null,
  title: "Severance",
  tmdb_id: 95_396,
  year: 2022,
  library: null,
};
export const RADIOHEAD: ArtistCandidateView = {
  country: "GB",
  disambiguation: "English rock band",
  mb_id: "a74b1b7f-71a5-4011-9441-d0b5e4122711",
  name: "Radiohead",
  sort_name: "Radiohead",
  library: null,
};
export const OK_COMPUTER: AlbumCandidateView = {
  artist_mb_id: RADIOHEAD.mb_id,
  artist_name: "Radiohead",
  cover_art_url: "https://coverartarchive.org/release-group/b1392450/front-500",
  mb_id: "b1392450-e666-3926-a536-22c65f834433",
  release_type: "Album",
  title: "OK Computer",
  year: 1997,
  library: null,
  artist_id: null,
};

export function stubMusicLookups(artists: ArtistCandidateView[], albums: AlbumCandidateView[]) {
  server.use(
    http.get("/api/artists/lookup", () => HttpResponse.json(artists)),
    http.get("/api/albums/lookup", () => HttpResponse.json(albums)),
  );
}

/** Opens the Add dialog over a list, as the admin shell hosts it, and says where the app is. */
export function openAddDialog(
  opening: AddTitleModalState,
  queryClient: QueryClient = testQueryClient(),
) {
  useUiStore.setState({ addTitleModal: opening });
  return renderWithProviders(
    <>
      <Routes>
        <Route path="*" element={<h1 tabIndex={-1}>Page</h1>} />
      </Routes>
      <AddTitleModalHost />
      <Location />
      <Toaster />
    </>,
    ["/admin/movies"],
    { queryClient },
  );
}
