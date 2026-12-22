import { beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse, type JsonBodyType } from "msw";

import { App } from "@/App";
import {
  makeAcquisitionStatus,
  makeAlbumPageMockup,
  makeArtistPageMockup,
  makeDownloadsMockup,
  makeMeResponse,
  makeMovieBrowseDetail,
  makeMovieCard,
  makeRequestView,
  makeScanIdle,
  makeSetupStatus,
  makeWildwoodMockup,
} from "@/test/fixtures";
import { homeToday, renderHome, serveHome } from "@/test/home";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { Location } from "@/test/where";

function serve(bodies: Readonly<Record<string, JsonBodyType>>): void {
  server.use(
    ...Object.entries(bodies).map(([path, body]) => http.get(path, () => HttpResponse.json(body))),
  );
}

function open(path: string) {
  renderWithProviders(
    <>
      <App />
      <Location />
    </>,
    [path],
  );
  return userEvent.setup();
}

function address(): string | null {
  return screen.getByTestId("location").textContent;
}

async function heading(name: string): Promise<HTMLElement> {
  return screen.findByRole("heading", { level: 1, name });
}

describe("going back in the admin", () => {
  beforeEach(() => {
    serveHome();
  });

  it("returns from a movie to the list with its lens and search", async () => {
    const { movie, acquisition } = makeWildwoodMockup(new Date());
    serve({
      "/api/movies": [movie],
      [`/api/movies/${movie.id}`]: movie,
      [`/api/movies/${movie.id}/acquisition`]: acquisition,
      [`/api/movies/${movie.id}/history`]: [],
      [`/api/movies/${movie.id}/files`]: [],
      "/api/quality-profiles": [],
      "/api/root-folders": [],
      "/api/webhooks-settings": {},
    });
    const user = open("/admin/movies?q=wild&sort=title");

    await user.click(await screen.findByRole("link", { name: new RegExp(movie.title) }));
    await waitFor(async () => expect(await heading(movie.title)).toHaveFocus());
    await user.click(within(screen.getByRole("main")).getByRole("link", { name: "Movies" }));

    expect(address()).toBe("/admin/movies?q=wild&sort=title");
    expect(document.title).toBe("Movies · cider");
    expect(screen.getByRole("link", { name: new RegExp(movie.title) })).toHaveFocus();
  });

  it("returns from an album to its artist with the fold open", async () => {
    const artist = makeArtistPageMockup();
    const { detail, files } = makeAlbumPageMockup(new Date());
    const release = artist.albums.find((album) => album.id === detail.album.id) ?? detail.album;
    const listed = {
      ...release,
      monitored: false,
      have_track_count: 0,
      state: "upcoming" as const,
    };
    serve({
      [`/api/artists/${artist.artist.id}`]: {
        ...artist,
        albums: [
          ...artist.albums.filter((album) => album.id !== listed.id),
          { ...listed, release_type: "Single" },
        ],
      },
      [`/api/albums/${listed.id}`]: {
        ...detail,
        artist_id: artist.artist.id,
        artist_name: artist.artist.name,
      },
      [`/api/albums/${listed.id}/files`]: files,
      [`/api/albums/${listed.id}/acquisition`]: makeAcquisitionStatus(),
    });
    const user = open(`/admin/artists/${artist.artist.id}`);

    await user.click(await screen.findByRole("button", { name: /^Singles/ }));
    const rows = within(screen.getByRole("main")).getAllByRole("link");
    const row = rows.find((link) => link.getAttribute("href") === `/admin/albums/${listed.id}`);
    await user.click(row ?? document.body);
    const album = await heading(detail.album.title);
    // The way back leads the page; its meta line names the artist again.
    const [back] = within(screen.getByRole("main")).getAllByRole("link");
    expect(back).toHaveTextContent(artist.artist.name);
    await user.click(back ?? document.body);

    expect(album).not.toBeInTheDocument();
    expect(address()).toBe(`/admin/artists/${artist.artist.id}?open=Single`);
    expect(await screen.findByRole("button", { name: /^Singles/ })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
  });

  it("returns from Downloads to Home with its last 7 days open", async () => {
    vi.useFakeTimers({ toFake: ["Date"], now: homeToday });
    serve({
      "/api/downloads": makeDownloadsMockup(homeToday),
      "/api/activity": { items: [], nextCursor: null },
    });
    renderHome();
    const user = userEvent.setup();

    await user.click(await screen.findByRole("button", { name: /^Last 7 days/ }));
    await user.click(await screen.findByRole("link", { name: /Nothing downloading/ }));
    await heading("Downloads");
    await user.click(within(screen.getByRole("main")).getByRole("link", { name: "Home" }));

    await heading("Home");
    expect(screen.getByRole("button", { name: /^Last 7 days/ })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
  });

  it("returns from Scan review to the first-run guide, on the link that opened it", async () => {
    serve({
      "/api/setup/status": makeSetupStatus({ has_root_folder: true }),
      "/api/library/scan": makeScanIdle(),
      "/api/library/scan/review": { items: [], total: 0 },
      "/api/root-folders": [],
      "/api/download-clients": [],
    });
    const user = open("/admin");

    await heading("Welcome to cider");
    expect(document.title).toBe("Setup · cider");
    await user.click(await screen.findByRole("link", { name: /^Review \d+/ }));
    await heading("Scan review");
    await user.click(screen.getByRole("link", { name: "Close" }));

    await heading("Welcome to cider");
    expect(document.title).toBe("Setup · cider");
    expect(screen.getByRole("link", { name: /^Review \d+/ })).toHaveFocus();
  });
});

describe("going back in the portal", () => {
  const FILM = { tmdb_id: 693134, title: "Dune: Part Two" };

  beforeEach(() => {
    serve({
      "/api/request/me": makeMeResponse(),
      "/api/request/browse/movies": [makeMovieCard(FILM)],
      "/api/request/browse/series": [],
      [`/api/request/browse/movies/${FILM.tmdb_id}`]: makeMovieBrowseDetail(FILM),
      "/api/request/me/requests": [makeRequestView({ kind: "movie", ...FILM })],
    });
  });

  it("returns to Browse with the search typed", async () => {
    const user = open("/request/browse?kind=movies&q=dune");
    await user.click(await screen.findByRole("link", { name: new RegExp(FILM.title) }));
    await heading(FILM.title);

    await user.click(within(screen.getByRole("main")).getByRole("link", { name: "Browse" }));

    expect(address()).toBe("/request/browse?kind=movies&q=dune");
    expect(await screen.findByRole("searchbox")).toHaveValue("dune");
  });

  it("names My requests on a title opened from there, and returns to it", async () => {
    const user = open("/request/me");
    await user.click(await screen.findByRole("link", { name: FILM.title }));
    await heading(FILM.title);
    const main = within(screen.getByRole("main"));
    expect(main.queryByRole("link", { name: "Browse" })).not.toBeInTheDocument();

    await user.click(main.getByRole("link", { name: "My requests" }));

    expect(address()).toBe("/request/me");
    expect(document.title).toBe("My requests · cider");
    expect(await screen.findByRole("link", { name: FILM.title })).toHaveFocus();
  });
});
