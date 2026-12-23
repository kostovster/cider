import { expect, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";
import { http, HttpResponse } from "msw";

import type {
  AlbumCandidateView,
  ArtistCandidateView,
  LibraryHitView,
  MovieCandidateView,
  SeriesCandidateView,
} from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { Location } from "@/test/where";
import { makeAlbumListItem, makeMovie } from "@/test/fixtures";
import { useUiStore } from "@/store";
import { CommandPalette } from "@/components/blocks/command-palette/palette";

/** Nothing in the library, no dialog open: what every palette test starts from. */
export function resetPalette() {
  stubLibrary({});
  useUiStore.getState().closeAddModal();
  useUiStore.getState().setCommandPaletteOpen(false);
}

export function movieHit(
  movie: Parameters<typeof makeMovie>[0],
  { match = "exact", held = true }: Partial<Pick<LibraryHitView, "match" | "held">> = {},
): LibraryHitView {
  return { match, held, title: { kind: "movie", ...makeMovie(movie) } };
}

export function albumHit(
  album: Parameters<typeof makeAlbumListItem>[0],
  { match = "exact", held = true }: Partial<Pick<LibraryHitView, "match" | "held">> = {},
): LibraryHitView {
  return { match, held, title: { kind: "album", ...makeAlbumListItem(album) } };
}

/** Answers the library's search only for the words it is expected to be asked. */
export function stubLibrary(answers: Readonly<Record<string, LibraryHitView[]>>) {
  server.use(
    http.get("/api/library/search", ({ request }) =>
      HttpResponse.json(answers[new URL(request.url).searchParams.get("q") ?? ""] ?? []),
    ),
  );
}

export function stubTmdb(movies: MovieCandidateView[], series: SeriesCandidateView[] = []) {
  const lookups: string[] = [];
  server.use(
    http.get("/api/movies/lookup", () => {
      lookups.push("movies");
      return HttpResponse.json(movies);
    }),
    http.get("/api/series/lookup", () => {
      lookups.push("series");
      return HttpResponse.json(series);
    }),
  );
  return lookups;
}

export function stubMusicbrainz(artists: ArtistCandidateView[], albums: AlbumCandidateView[]) {
  server.use(
    http.get("/api/artists/lookup", () => HttpResponse.json(artists)),
    http.get("/api/albums/lookup", () => HttpResponse.json(albums)),
  );
}

export function movieCandidate(overrides: Partial<MovieCandidateView> = {}): MovieCandidateView {
  return { title: "Silo", tmdb_id: 1, year: 2020, poster_url: null, library: null, ...overrides };
}

export function artistCandidate(overrides: Partial<ArtistCandidateView> = {}): ArtistCandidateView {
  return { name: "Daft Punk", mb_id: "artist-1", library: null, ...overrides };
}

export function albumCandidate(overrides: Partial<AlbumCandidateView> = {}): AlbumCandidateView {
  return {
    title: "Discovery",
    mb_id: "album-1",
    artist_mb_id: "artist-1",
    artist_name: "Daft Punk",
    cover_art_url: "https://coverartarchive.org/release-group/1/front-500",
    release_type: "Album",
    year: 2001,
    library: null,
    artist_id: null,
    ...overrides,
  };
}

/** The palette open over a page; `onClose` is called once it closes. */
export function renderOpenPalette() {
  const onClose = vi.fn();
  useUiStore.getState().setCommandPaletteOpen(true);
  useUiStore.subscribe(({ commandPaletteOpen }) => {
    if (!commandPaletteOpen) {
      onClose();
    }
  });
  const utils = renderWithProviders(
    <>
      <Routes>
        <Route
          path="/admin/*"
          element={
            <>
              <CommandPalette />
              <Location />
            </>
          }
        />
      </Routes>
      <Toaster />
    </>,
    ["/admin/movies"],
  );
  return { onClose, ...utils };
}

export function field(): HTMLElement {
  return screen.getByPlaceholderText(/Search library/);
}

export function groupNames(): string[] {
  return screen
    .getAllByRole("group")
    .map((g) => g.getAttribute("aria-labelledby") ?? "")
    .map((id) => document.getElementById(id)?.textContent ?? "");
}

export function optionsIn(group: HTMLElement): (string | null)[] {
  return within(group)
    .getAllByRole("option")
    .map((o) => o.textContent);
}

export function selectedRow(): HTMLElement | null {
  return screen.queryByRole("option", { selected: true });
}

export async function expectAt(path: string) {
  await waitFor(() => expect(screen.getByTestId("location")).toHaveTextContent(path));
}
