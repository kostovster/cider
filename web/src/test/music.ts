import { createElement, Fragment } from "react";
import { expect, vi } from "vitest";
import { screen, within } from "@testing-library/react";
import { http, HttpResponse, ws } from "msw";
import { Toaster } from "sonner";

import type { AlbumListItemView, ArtistView } from "@/lib/api";
import { App } from "@/App";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeHomeView, makeIdentity, makeMusicMockup, makeSetupStatus } from "@/test/fixtures";
import { Artists } from "@/routes/admin/Artists";
import { Where } from "@/test/where";

export const MUSIC_MOCKUP = makeMusicMockup(new Date());

export function mockupArtists(...names: string[]): {
  artists: ArtistView[];
  albums: AlbumListItemView[];
} {
  const artists = MUSIC_MOCKUP.artists.filter((artist) => names.includes(artist.name));
  const ids = new Set(artists.map((artist) => artist.id));
  return { artists, albums: MUSIC_MOCKUP.albums.filter((album) => ids.has(album.artist_id)) };
}

export function stubDesktop(): void {
  stubWidth(Number.POSITIVE_INFINITY);
}

// A `(min-width: <n>px)` query matches when n is at most `width`.
export function stubWidth(width: number): void {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: Number(/\(min-width: (\d+)px\)/.exec(query)?.[1] ?? Number.NaN) <= width,
    media: query,
    onchange: null,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    addListener: () => undefined,
    removeListener: () => undefined,
    dispatchEvent: () => false,
  }));
}

// Answers the two music lists, counting the loads; each must load unfiltered.
export function serveMusicLists({
  artists = MUSIC_MOCKUP.artists,
  albums = MUSIC_MOCKUP.albums,
}: {
  artists?: ArtistView[] | (() => Response);
  albums?: AlbumListItemView[] | (() => Response);
} = {}): { artists: number; albums: number } {
  const calls = { artists: 0, albums: 0 };
  server.use(
    http.get("/api/artists", ({ request }) => {
      calls.artists += 1;
      expect(new URL(request.url).search, "the list loads unfiltered").toBe("");
      return typeof artists === "function" ? artists() : HttpResponse.json(artists);
    }),
    http.get("/api/albums", ({ request }) => {
      calls.albums += 1;
      expect(new URL(request.url).search, "the list loads unfiltered").toBe("");
      return typeof albums === "function" ? albums() : HttpResponse.json(albums);
    }),
  );
  return calls;
}

export function renderMusic(entry = "/admin/artists") {
  return renderWithProviders(
    createElement(
      Fragment,
      null,
      createElement(Artists),
      createElement(Where),
      createElement(Toaster),
    ),
    [entry],
  );
}

const queueSocket = ws.link(/\/ws$/);

export function renderMusicInShell(
  entry: string,
  onSocket: (client: { send: (data: string) => void }) => void = () => undefined,
) {
  server.use(
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
    http.get("/api/admin/requests", () => HttpResponse.json([])),
    http.get("/api/home", () => HttpResponse.json(makeHomeView())),
    http.get("/api/setup/status", () =>
      HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000 })),
    ),
    queueSocket.addEventListener("connection", ({ client }) => onSocket(client)),
  );
  return renderWithProviders(createElement(App), [entry]);
}

export function htmlElement(node: Element | null | undefined): HTMLElement {
  if (!(node instanceof HTMLElement)) {
    throw new Error("expected an HTML element");
  }
  return node;
}

export function cellTexts(row: HTMLElement): string[] {
  return within(row)
    .getAllByRole("cell")
    .map((cell) => {
      const copy = cell.cloneNode(true) as HTMLElement;
      copy.querySelectorAll("[aria-hidden]").forEach((hidden) => hidden.remove());
      return copy.textContent ?? "";
    });
}

export function inPageOrder(names: readonly string[]): string[] {
  return [...names].sort((a, b) =>
    screen.getByText(a).compareDocumentPosition(screen.getByText(b)) &
    Node.DOCUMENT_POSITION_FOLLOWING
      ? -1
      : 1,
  );
}

export function chipNames(): string[] {
  return within(screen.getByRole("radiogroup", { name: "Show" }))
    .getAllByRole("radio")
    .map((chip) => chip.textContent ?? "");
}
