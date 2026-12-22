import { describe, expect, it, vi } from "vitest";
import type { QueryClient } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";
import type { PathParams } from "msw";
import { Toaster } from "sonner";

import type { ArtistDetailView, UpdateArtistRequest } from "@/lib/api";
import { formatDayMonth } from "@/lib/format";
import { server } from "@/test/server";
import { clientHoldingHome, renderWithProviders, staleHomeReads } from "@/test/render";
import {
  apiError,
  makeAlbum,
  makeArtistPageMockup,
  makeSearchMissingView as tally,
} from "@/test/fixtures";
import { renderMusicInShell, stubDesktop } from "@/test/music";
import { ArtistDetail } from "@/routes/admin/ArtistDetail";

const MOCKUP = makeArtistPageMockup();
const NAME = MOCKUP.artist.name;

function serveArtist(detail: ArtistDetailView = MOCKUP): { reads: number } {
  const counter = { reads: 0 };
  server.use(
    http.get(`/api/artists/${detail.artist.id}`, () => {
      counter.reads += 1;
      return HttpResponse.json(detail);
    }),
  );
  return counter;
}

function renderArtist(queryClient?: QueryClient) {
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/admin/artists/:id" element={<ArtistDetail />} />
        <Route path="/admin/artists" element={<p>Music page</p>} />
      </Routes>
      <Toaster />
    </>,
    [`/admin/artists/${MOCKUP.artist.id}`],
    queryClient === undefined ? {} : { queryClient },
  );
}

async function loaded() {
  return screen.findByRole("heading", { level: 1, name: NAME });
}

function sections(): string[] {
  return screen
    .getAllByRole("heading", { level: 2 })
    .map((heading) => heading.parentElement?.textContent ?? "");
}

function cards(group: string): string[][] {
  const heading = screen.getByRole("heading", { level: 2, name: group });
  const list = heading.parentElement?.nextElementSibling;
  if (!(list instanceof HTMLElement)) {
    throw new Error(`no grid after ${group}`);
  }
  return within(list)
    .getAllByRole("listitem")
    .map((card) =>
      [...card.querySelectorAll("a > span:not([aria-hidden])")].map(
        (part) => part.textContent ?? "",
      ),
    );
}

describe("ArtistDetail header", () => {
  it("names the artist, its releases and monitoring, and the incomplete release", async () => {
    stubDesktop();
    serveArtist();
    renderArtist();

    await loaded();
    expect(screen.getByRole("link", { name: "Music" })).toHaveAttribute("href", "/admin/artists");
    expect(screen.getByText("8 releases · Monitored")).toBeInTheDocument();
    const sentence = screen.getByText(/^7 of 8 complete/);
    expect(sentence).toHaveTextContent(
      "7 of 8 complete · Take a Look Around (Remixes) is missing 1 track",
    );
    expect(
      within(sentence).getByRole("link", { name: "Take a Look Around (Remixes)" }),
    ).toHaveAttribute("href", "/admin/albums/105");
  });

  it("names two incomplete releases and counts more", async () => {
    stubDesktop();
    const albums = MOCKUP.albums.map((album, i) =>
      i < 2 ? { ...album, have_track_count: 0, state: "missing" as const } : album,
    );
    serveArtist({ ...MOCKUP, albums });
    renderArtist();

    await loaded();
    expect(screen.getByText(/^7 of 8 complete/)).toHaveTextContent(
      "7 of 8 complete · 3 releases are missing tracks",
    );
  });

  it("leaves unmonitored incomplete releases out of the sentence", async () => {
    stubDesktop();
    const albums = MOCKUP.albums.map((album) =>
      album.state === "missing" ? { ...album, monitored: false } : album,
    );
    serveArtist({ ...MOCKUP, albums });
    renderArtist();

    await loaded();
    expect(screen.getByText(/^7 of 8 complete/)).toHaveTextContent(/^7 of 8 complete$/);
  });

  it("shows the count as a chip on the phone", async () => {
    serveArtist();
    renderArtist();

    await loaded();
    expect(screen.getByText("7 of 8 complete")).toHaveClass("text-status-missing", "rounded-full");
  });

  it("draws the artist's initials where no image is served", async () => {
    serveArtist();
    renderArtist();

    await loaded();
    expect(screen.getByText("T")).toHaveClass("rounded-full");
  });
});

describe("ArtistDetail discography", () => {
  it("groups the releases by type, oldest first, each with its year, tracks and chip", async () => {
    stubDesktop();
    serveArtist();
    renderArtist();

    await loaded();
    expect(sections()).toEqual(["Albums2", "EPs3", "Singles3", "About", "History"]);
    expect(cards("Albums")).toEqual([
      ["Be Strong", "2012 · 24 tracks", "Complete"],
      ["The Night Is Young", "2014 · 12 tracks", "Complete"],
    ]);
    expect(cards("Singles")).toEqual([
      ["Take a Look Around (Remixes)", "2012 · 5 tracks", "4 of 5 tracks"],
      ["Warm & Easy", "2012 · 5 tracks", "Complete"],
      ["Angel (Touch Me)", "2014 · 5 tracks", "Complete"],
    ]);
    expect(screen.getByRole("link", { name: /^Be Strong2012/ })).toHaveAttribute(
      "href",
      "/admin/albums/100",
    );
  });

  it("lays the grid out as 160 px covers from lg and two up below it", async () => {
    serveArtist();
    renderArtist();

    await loaded();
    const grid = screen.getAllByRole("list")[0];
    expect(grid).toHaveClass("grid-cols-2", "lg:grid-cols-[repeat(auto-fill,160px)]");
  });

  it("lists a release type the client does not know after the known ones", async () => {
    serveArtist({
      ...MOCKUP,
      albums: [
        ...MOCKUP.albums,
        makeAlbum({ id: 200, title: "Spoken", release_type: "Audiobook" }),
      ],
    });
    renderArtist();

    await loaded();
    expect(sections()).toEqual(["Albums2", "EPs3", "Singles3", "Audiobook1", "About", "History"]);
  });

  it("reads an artist with no releases as having none", async () => {
    serveArtist({ ...MOCKUP, albums: [], bio: null });
    renderArtist();

    expect(await screen.findByText("No albums yet")).toBeInTheDocument();
  });
});

describe("ArtistDetail biography", () => {
  it("clamps the biography to three lines and links its source", async () => {
    serveArtist();
    renderArtist();

    await loaded();
    expect(screen.getByText(/^The 2 Bears are a British musical duo/)).toHaveClass("line-clamp-3");
    expect(screen.getByRole("link", { name: "Read more" })).toHaveAttribute(
      "href",
      "https://en.wikipedia.org/wiki/The_2_Bears",
    );
    expect(screen.getByText(/From Wikipedia/)).toBeInTheDocument();
  });

  it("has no About section without a biography", async () => {
    serveArtist({ ...MOCKUP, bio: null, bio_source_url: null });
    renderArtist();

    await loaded();
    expect(screen.queryByRole("heading", { name: "About" })).not.toBeInTheDocument();
  });
});

function historyLines(): string[][] {
  const heading = screen.getByRole("heading", { level: 2, name: "History" });
  const list = heading.parentElement?.nextElementSibling;
  if (!(list instanceof HTMLElement)) {
    throw new Error("no list after History");
  }
  return within(list)
    .getAllByRole("listitem")
    .map((line) => [...line.children].map((part) => part.textContent ?? ""));
}

describe("ArtistDetail history", () => {
  it("lists the artist's history, a line per album, kind and day, newest first, each album a link", async () => {
    stubDesktop();
    serveArtist();
    renderArtist();

    await loaded();
    const days = MOCKUP.history.map((line) => formatDayMonth(line.at));
    expect(historyLines()).toEqual([
      ["Take a Look Around (Remixes) · Imported 4 tracks", days[0]],
      [
        "Take a Look Around (Remixes) · Grabbed 5 tracks · The 2 Bears - Take a Look Around (Remixes) [2012] [MP3 320]",
        days[1],
      ],
      ["Be Strong · Imported 24 tracks", days[2]],
      ["Be Strong · Failed 24 tracks · The 2 Bears - Be Strong (2012) FLAC", days[3]],
    ]);
    const list = screen.getByRole("heading", { level: 2, name: "History" }).parentElement
      ?.nextElementSibling as HTMLElement;
    expect(
      within(list)
        .getAllByRole("link")
        .map((link) => [link.textContent, link.getAttribute("href")]),
    ).toEqual([
      ["Take a Look Around (Remixes)", "/admin/albums/105"],
      ["Take a Look Around (Remixes)", "/admin/albums/105"],
      ["Be Strong", "/admin/albums/100"],
      ["Be Strong", "/admin/albums/100"],
    ]);
    const release = within(list).getAllByText(/^· The 2 Bears/)[0];
    expect(release).toHaveClass("font-mono", "text-muted-foreground");
    expect(release?.parentElement).toHaveClass("truncate");
  });

  it("opens the album from a whole history row on the phone", async () => {
    serveArtist();
    renderArtist();

    await loaded();
    const list = screen.getByRole("heading", { level: 2, name: "History" }).parentElement
      ?.nextElementSibling as HTMLElement;
    expect(
      within(list)
        .getAllByRole("listitem")
        .map((row) => {
          const link = within(row).getByRole("link");
          return [link.textContent, link.getAttribute("href"), link === row.firstElementChild];
        }),
    ).toEqual(
      (
        [
          ["Take a Look Around (Remixes)", "Imported 4 tracks", 105],
          ["Take a Look Around (Remixes)", "Grabbed 5 tracks", 105],
          ["Be Strong", "Imported 24 tracks", 100],
          ["Be Strong", "Failed 24 tracks", 100],
        ] as const
      ).map(([album, event, id], i) => [
        `${album} ${formatDayMonth(MOCKUP.history[i]?.at ?? "")} ${event}`,
        `/admin/albums/${id}`,
        true,
      ]),
    );
  });

  it("names what a line's file notes record in words, with no file path", async () => {
    stubDesktop();
    const at = "2026-11-18T12:00:00Z";
    const line = { album_id: 100, release_title: null, track_count: 3, at };
    serveArtist({
      ...MOCKUP,
      history: [
        { ...line, event: "deleted", note: "file_vanished" },
        { ...line, event: "failed", note: "import_conflict" },
      ],
    });
    renderArtist();

    await loaded();
    expect(historyLines()).toEqual([
      ["Be Strong · Deleted 3 tracks · disappeared outside cider", formatDayMonth(at)],
      ["Be Strong · Failed 3 tracks · import conflict", formatDayMonth(at)],
    ]);
  });

  it("says so when nothing has been grabbed or imported for this artist yet", async () => {
    serveArtist({ ...MOCKUP, history: [] });
    renderArtist();

    await loaded();
    expect(
      screen.getByText("Nothing has been grabbed or imported for this artist yet."),
    ).toBeInTheDocument();
  });
});

describe("ArtistDetail actions", () => {
  it("runs the artist's Search missing and confirms its tally", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveArtist();
    server.use(
      http.post("/api/artists/1/search-missing", () => HttpResponse.json(tally({ grabbed: 1 }))),
    );
    renderArtist();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Grabbed 1 missing album")).toBeInTheDocument();
  });

  it("shows a failed Search missing under the header", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveArtist();
    server.use(
      http.post("/api/artists/1/search-missing", () =>
        apiError(503, "unavailable", "No indexer is enabled."),
      ),
    );
    renderArtist();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("No indexer is enabled.");
  });

  it("does not show one artist's failed search under another artist's header", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const other: ArtistDetailView = {
      ...MOCKUP,
      artist: { ...MOCKUP.artist, id: 2, name: "Another Artist" },
    };
    serveArtist();
    serveArtist(other);
    server.use(
      http.post("/api/artists/1/search-missing", () => HttpResponse.json(tally({ errored: 1 }))),
    );
    renderWithProviders(
      <>
        <Routes>
          <Route path="/admin/artists/:id" element={<ArtistDetail />} />
        </Routes>
        <Link to="/admin/artists/1">go A</Link>
        <Link to="/admin/artists/2">go B</Link>
      </>,
      ["/admin/artists/2"],
    );
    await screen.findByRole("heading", { level: 1, name: "Another Artist" });
    await user.click(screen.getByRole("link", { name: "go A" }));
    await loaded();
    await user.click(screen.getByRole("button", { name: "Search missing" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The search failed.");

    await user.click(screen.getByRole("link", { name: "go B" }));

    await screen.findByRole("heading", { level: 1, name: "Another Artist" });
    expect(screen.queryByText("The search failed.")).not.toBeInTheDocument();
  });

  it("shows a refused Monitor where the switch is, naming the profile", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveArtist({ ...MOCKUP, artist: { ...MOCKUP.artist, monitored: false } });
    const refusal =
      'the metadata profile "None" allows none of the albums this artist\'s discography ' +
      "lists, so none was monitored; give the artist a profile that allows them, or monitor " +
      "an album on its own";
    server.use(http.patch("/api/artists/1", () => apiError(409, "conflict", refusal)));
    renderArtist();

    await loaded();
    await user.click(screen.getByRole("button", { name: "Monitor" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(refusal);
  });

  it("switches the artist's monitoring from Monitored", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveArtist();
    const sent: UpdateArtistRequest[] = [];
    server.use(
      http.patch<PathParams, UpdateArtistRequest>("/api/artists/1", async ({ request }) => {
        sent.push(await request.json());
        return HttpResponse.json({ ...MOCKUP.artist, monitored: false });
      }),
    );
    renderArtist();

    await loaded();
    const monitored = screen.getByRole("button", { name: "Monitored" });
    expect(monitored).toHaveAttribute("aria-pressed", "true");
    await user.click(monitored);

    await waitFor(() => expect(sent).toEqual([{ monitored: false }]));
  });

  it("deletes the artist from its menu and returns to Music", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveArtist();
    server.use(http.delete("/api/artists/1", () => new HttpResponse(null, { status: 204 })));
    renderArtist();

    await loaded();
    await user.click(screen.getByRole("button", { name: "More actions" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: `Delete ${NAME}?` });
    await user.click(within(dialog).getByRole("button", { name: "Delete artist" }));

    expect(await screen.findByText("Music page")).toBeInTheDocument();
  });

  it("marks Home and the calendar stale once the monitoring switch went through", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveArtist();
    server.use(
      http.patch("/api/artists/1", () => HttpResponse.json({ ...MOCKUP.artist, monitored: false })),
    );
    const queryClient = clientHoldingHome();
    renderArtist(queryClient);

    await loaded();
    await user.click(screen.getByRole("button", { name: "Monitored" }));

    await waitFor(() =>
      expect(staleHomeReads(queryClient)).toEqual({ home: true, calendar: true }),
    );
  });

  it("reads nothing of a deleted artist again, and marks Home and the calendar stale", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const artist = serveArtist();
    let readsAtDelete: number | null = null;
    server.use(
      http.delete("/api/artists/1", () => {
        readsAtDelete = artist.reads;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const queryClient = clientHoldingHome();
    renderArtist(queryClient);

    await loaded();
    await user.click(screen.getByRole("button", { name: "More actions" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("dialog", { name: `Delete ${NAME}?` });
    await user.click(within(dialog).getByRole("button", { name: "Delete artist" }));
    await screen.findByText("Music page");
    await screen.findByText(`Deleted “${NAME}”`);

    expect({ reads: artist.reads, stale: staleHomeReads(queryClient) }).toEqual({
      reads: readsAtDelete,
      stale: { home: true, calendar: true },
    });
  });

  it("draws the phone row: Search missing, then Monitored and the menu as 44 px icons", async () => {
    serveArtist();
    renderArtist();

    await loaded();
    expect(screen.getByRole("button", { name: "Search missing" })).toHaveClass("h-11", "flex-1");
    expect(screen.getByRole("button", { name: "Monitored" })).toHaveClass("size-11");
    expect(screen.getByRole("button", { name: "More actions" })).toHaveClass("size-11");
  });
});

describe("ArtistDetail states", () => {
  it("makes no request on a timer, and re-reads when a music frame says the library changed", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let socket: { send: (data: string) => void } | null = null;
    const counter = serveArtist();
    renderMusicInShell("/admin/artists/1", (client) => {
      socket = client;
    });

    await loaded();
    await act(() => vi.advanceTimersByTimeAsync(15_000));
    expect(counter.reads).toBe(1);

    await waitFor(() => expect(socket).not.toBeNull());
    act(() =>
      socket?.send(
        JSON.stringify({
          type: "library.update",
          payload: { media_type: "music", action: "changed", id: 1 },
        }),
      ),
    );
    await waitFor(() => expect(counter.reads).toBe(2));
  });
});
