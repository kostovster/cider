import { createElement, Fragment } from "react";
import { vi } from "vitest";
import { screen, within } from "@testing-library/react";
import { http, HttpResponse, ws } from "msw";
import { Toaster } from "sonner";

import type { ArtistView } from "@/lib/api";
import { App } from "@/App";
import { serveList, server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeHomeView, makeIdentity, makeSetupStatus } from "@/test/fixtures";
import { makeMusicMockup } from "@/test/mockups/artists";
import { Artists } from "@/routes/admin/Artists";
import { Where } from "@/test/where";

export const MUSIC_MOCKUP = makeMusicMockup();

export function mockupArtists(...names: string[]): ArtistView[] {
  return MUSIC_MOCKUP.filter((artist) => names.includes(artist.name));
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

/** Answers the artist list with `body`, or what it returns; returns each load's query. */
export function serveArtists(
  body: readonly ArtistView[] | (() => Response) = MUSIC_MOCKUP,
): string[] {
  return serveList("/api/artists", body);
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
      return copy.textContent;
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
    .map((chip) => chip.textContent);
}
