import { describe, expect, it, vi } from "vitest";
import type { QueryClient } from "@tanstack/react-query";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";
import type { PathParams } from "msw";
import { Toaster } from "sonner";

import type {
  ArtistDetailView,
  GetStudioAlbumsRequest,
  SetAlbumMonitoredRequest,
  UpdateArtistRequest,
} from "@/lib/api";
import { formatDayMonth } from "@/lib/format";
import { server } from "@/test/server";
import { clientHoldingHome, renderWithProviders, staleHomeReads } from "@/test/render";
import {
  apiError,
  makeAlbum,
  makeQueueItem,
  makeSearchMissingView as tally,
} from "@/test/fixtures";
import { makeArtistPageMockup } from "@/test/mockups/artist-album";
import { renderMusicInShell, stubDesktop } from "@/test/music";
import { layOutText } from "@/test/text-layout";
import { Where } from "@/test/where";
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

// Releases cider only lists: nothing on disk, not monitored, no track list read.
const LISTED = (
  [
    [400, "Ep", "Bears in Space", 2010],
    [401, "Single", "Work", 2013],
    [402, "Single", "Heart of the Congos", null],
  ] as const
).map(([id, release_type, title, year]) =>
  makeAlbum({
    id,
    release_type,
    title,
    released_at: year === null ? null : `${year}-01-01T00:00:00Z`,
    monitored: false,
    state: "upcoming",
  }),
);

function renderArtist({
  queryClient,
  query = "",
}: { queryClient?: QueryClient; query?: string } = {}) {
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/admin/artists/:id" element={<ArtistDetail />} />
        <Route path="/admin/artists" element={<p>Music page</p>} />
      </Routes>
      <Where />
      <Toaster />
    </>,
    [`/admin/artists/${MOCKUP.artist.id}${query}`],
    queryClient === undefined ? {} : { queryClient },
  );
}

function address() {
  const [search = "", how] = screen.getByTestId("where").textContent.split(" ");
  const params = new URLSearchParams(search);
  return { open: params.get("open"), from: params.get("from"), how };
}

function folds(): (string | null)[][] {
  return screen.getAllByRole("heading", { level: 3 }).map((heading) => {
    const fold = within(heading).getByRole("button");
    return [fold.textContent, fold.getAttribute("aria-expanded")];
  });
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
      [...card.querySelectorAll("a > span:not([aria-hidden])")].map((part) => part.textContent),
    );
}

describe("ArtistDetail header", () => {
  it.each(["phone", "desktop"])("names the incomplete release on the %s", async (width) => {
    if (width === "desktop") {
      stubDesktop();
    }
    serveArtist();
    renderArtist();

    await loaded();
    expect(screen.getByRole("link", { name: "Music" })).toHaveAttribute("href", "/admin/artists");
    const sentence = screen.getByText(/is missing 1 track$/);
    expect(sentence).toHaveTextContent(/^Take a Look Around \(Remixes\) is missing 1 track$/);
    expect(
      within(sentence).getByRole("link", { name: "Take a Look Around (Remixes)" }),
    ).toHaveAttribute("href", "/admin/albums/105");
  });

  it.each([
    [2, "Be Strong and Take a Look Around (Remixes) are missing tracks"],
    [3, "3 releases are missing tracks"],
  ])("names two incomplete releases and counts more: %i", async (count, clause) => {
    stubDesktop();
    const albums = MOCKUP.albums.map((album, i) =>
      i < count - 1 ? { ...album, have_track_count: 1, state: "missing" as const } : album,
    );
    serveArtist({ ...MOCKUP, albums });
    renderArtist();

    await loaded();
    expect(screen.getByText(/are missing tracks$/).textContent).toBe(clause);
  });

  it.each([
    [
      "an incomplete release it does not watch",
      MOCKUP.albums.map((album) =>
        album.state === "missing" ? { ...album, monitored: false } : album,
      ),
    ],
    ["complete releases alone", MOCKUP.albums.slice(0, 2)],
  ])("has one line under its name with %s, the count left to the shelf", async (_, albums) => {
    serveArtist({ ...MOCKUP, albums, bio: null });
    renderArtist();

    const name = await loaded();
    expect(screen.getByRole("banner")).toHaveTextContent(
      new RegExp(`^MusicT?${NAME}cider adds their new albums$`),
    );
    expect(name.nextElementSibling).toHaveTextContent("cider adds their new albums");
    expect(name.nextElementSibling?.nextElementSibling).toBeNull();
    expect(sections()[0]).toBe(`In your library${albums.length}`);
  });

  it.each([
    ["phone", MOCKUP.albums.slice(0, 1), "Downloading 45%"],
    ["phone", MOCKUP.albums, "Take a Look Around (Remixes) is missing 1 track · downloading 45%"],
    ["desktop", MOCKUP.albums.slice(0, 1), "Downloading 45%"],
  ])("says on the %s how far the artist's download is", async (width, albums, words) => {
    if (width === "desktop") {
      stubDesktop();
    }
    serveArtist({ ...MOCKUP, albums });
    const sockets: { send: (data: string) => void }[] = [];
    renderMusicInShell(`/admin/artists/${MOCKUP.artist.id}`, (client) => sockets.push(client));

    await loaded();
    await waitFor(() => expect(sockets).toHaveLength(1));
    const item = makeQueueItem({
      progress: 0.45,
      state: { kind: "downloading" },
      artist_id: MOCKUP.artist.id,
      album_id: 100,
    });
    act(() => sockets[0]?.send(JSON.stringify({ type: "queue.update", payload: [item] })));

    const header = screen.getByRole("banner");
    expect(await within(header).findByText(/ownloading 45%$/)).toHaveTextContent(words, {
      normalizeWhitespace: true,
    });
  });

  it.each(["phone", "desktop"])(
    "says that nothing is in the library yet on the %s, where no shelf says it",
    async (width) => {
      if (width === "desktop") {
        stubDesktop();
      }
      serveArtist({ ...MOCKUP, albums: [LISTED[0] ?? makeAlbum()] });
      renderArtist();

      await loaded();
      const header = within(screen.getByRole("banner"));
      expect(header.getByText("Nothing in your library yet")).toBeInTheDocument();
    },
  );

  it("says cider adds their new albums whatever is monitored", async () => {
    serveArtist({ ...MOCKUP, artist: { ...MOCKUP.artist, monitored: false } });
    renderArtist();

    await loaded();
    expect(screen.getByText("cider adds their new albums")).toBeInTheDocument();
  });

  it.each([
    [[], "cider adds nothing new by them"],
    [["Album", "Ep"], "cider adds their new releases"],
    [["Single"], "cider adds their new releases"],
  ])("says what a new release brings when the profile allows %j", async (types, words) => {
    serveArtist({ ...MOCKUP, new_release_types: types });
    renderArtist();

    await loaded();
    expect(screen.getByText(words)).toBeInTheDocument();
  });

  it("draws the artist's initials where no image is served", async () => {
    serveArtist();
    renderArtist();

    await loaded();
    expect(screen.getByText("T")).toHaveClass("rounded-full");
  });
});

describe("ArtistDetail releases", () => {
  it("leads with the albums in the library, monitored or not", async () => {
    stubDesktop();
    const albums = MOCKUP.albums
      .slice(0, 6)
      .map((album) =>
        album.id === 100 || album.id === 105 ? { ...album, monitored: false } : album,
      );
    serveArtist({ ...MOCKUP, albums });
    renderArtist();

    await loaded();
    expect(sections()).toEqual(["In your library6", "History"]);
    expect(cards("In your library")).toEqual([
      ["The Night Is Young", "2014 · 12 tracks", "Complete"],
      ["Be Strong", "2012 · 24 tracks", "Complete"],
      ["Be Strong (Remixes)", "2012 · 3 tracks", "Complete"],
      ["Take a Look Around (Remixes)", "2012 · Not monitored", "4 of 5 tracks"],
      ["The Todd Terry Mixes", "2012 · 4 tracks", "Complete"],
      ["Curious Nature Remixes", "2011 · 5 tracks", "Complete"],
    ]);
    expect(screen.getByRole("link", { name: /^Be Strong2012/ })).toHaveAttribute(
      "href",
      "/admin/albums/100",
    );
  });

  it("lists what is wanted after them", async () => {
    serveArtist({
      ...MOCKUP,
      albums: [
        ...MOCKUP.albums,
        makeAlbum({ id: 300, title: "Untold", state: "upcoming", released_at: null }),
        makeAlbum({ id: 301, title: "Expected", track_count: 9 }),
      ],
    });
    renderArtist();

    await loaded();
    expect(sections()).toEqual(["In your library8", "Wanted2", "History"]);
    expect(cards("Wanted")).toEqual([
      ["Expected", "1997", "Missing"],
      ["Untold", "", "No track list yet"],
    ]);
  });

  it("folds the rest into one line per type", async () => {
    serveArtist({ ...MOCKUP, albums: [...MOCKUP.albums, ...LISTED] });
    renderArtist();

    await loaded();
    expect(sections()).toEqual(["In your library8", "More by The 2 Bears3", "History"]);
    expect(folds()).toEqual([
      ["EPs 1", "false"],
      ["Singles 2", "false"],
    ]);
    expect(screen.queryByText("Heart of the Congos")).not.toBeInTheDocument();
  });

  it("opens a type in place and keeps it in the address", async () => {
    const user = userEvent.setup();
    serveArtist({ ...MOCKUP, albums: [...MOCKUP.albums, ...LISTED] });
    renderArtist({ query: "?open=Ep,Mixtape&from=home" });

    await loaded();
    expect(folds()).toEqual([
      ["EPs 1", "true"],
      ["Singles 2", "false"],
    ]);

    await user.click(screen.getByRole("button", { name: "Singles 2" }));
    expect(address()).toEqual({ open: "Ep,Mixtape,Single", from: "home", how: "REPLACE" });
    expect(screen.getByRole("link", { name: /^Heart of the Congos/ })).toHaveAttribute(
      "href",
      "/admin/albums/402",
    );

    await user.click(screen.getByRole("button", { name: "EPs 1" }));
    await user.click(screen.getByRole("button", { name: "Singles 2" }));
    expect(address()).toEqual({ open: "Mixtape", from: "home", how: "REPLACE" });
    expect(screen.queryByText("Heart of the Congos")).not.toBeInTheDocument();
  });

  it("shows no track count for a release it never read", async () => {
    serveArtist({ ...MOCKUP, albums: [...MOCKUP.albums, ...LISTED] });
    renderArtist({ query: "?open=Ep,Single" });

    await loaded();
    expect(
      screen
        .getAllByRole("link", { name: /^(Bears in Space|Heart of the Congos|Work)/ })
        .map((link) => link.textContent),
    ).toEqual(["Bears in Space2010", "Work2013", "Heart of the CongosNo year"]);
  });

  it("titles the folded list Releases when nothing is held or wanted", async () => {
    serveArtist({ ...MOCKUP, albums: LISTED });
    renderArtist();

    await loaded();
    expect(sections()).toEqual(["Releases3", "History"]);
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
        makeAlbum({ id: 200, title: "Spoken", release_type: "Audiobook", monitored: false }),
        ...LISTED,
      ],
    });
    renderArtist();

    await loaded();
    expect(folds().map(([name]) => name)).toEqual(["EPs 1", "Singles 2", "Audiobook 1"]);
  });

  it("reads an artist with no releases as having none", async () => {
    serveArtist({ ...MOCKUP, albums: [], bio: null });
    renderArtist();

    expect(await screen.findByText("No albums yet")).toBeInTheDocument();
  });
});

describe("ArtistDetail biography", () => {
  const about = () =>
    within(within(screen.getByRole("banner")).getByRole("region", { name: "About" }));

  it("stands in the header, its source linked whether it is cut or open", async () => {
    layOutText(300);
    const user = userEvent.setup();
    serveArtist();
    renderArtist();

    await loaded();
    expect(about().getByText(/^The 2 Bears are a British musical duo/)).toBeInTheDocument();
    for (const button of ["More", "Less"]) {
      expect(about().getByRole("link", { name: "Wikipedia" })).toHaveAttribute(
        "href",
        "https://en.wikipedia.org/wiki/The_2_Bears",
      );
      await user.click(about().getByRole("button", { name: button }));
    }
  });

  it("keeps the opened release types beside the opened text in the address", async () => {
    layOutText(300);
    const user = userEvent.setup();
    serveArtist({ ...MOCKUP, albums: [...MOCKUP.albums, ...LISTED] });
    renderArtist({ query: "?open=Single" });

    await loaded();
    await user.click(about().getByRole("button", { name: "More" }));

    expect(address()).toMatchObject({ open: "Single,about", how: "REPLACE" });
    expect(folds()).toContainEqual(["Singles 2", "true"]);
  });

  it("names no source of a text served without one", async () => {
    serveArtist({ ...MOCKUP, bio_source_url: null });
    renderArtist();

    await loaded();
    expect(about().getByText(/^The 2 Bears are a British musical duo/)).toBeInTheDocument();
    expect(screen.queryByText(/Wikipedia/)).toBeNull();
  });

  it("is not there of an artist without one", async () => {
    serveArtist({ ...MOCKUP, bio: null, bio_source_url: null });
    renderArtist();

    await loaded();
    expect(screen.queryByRole("region", { name: "About" })).toBeNull();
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
    .map((line) => [...line.children].map((part) => part.textContent));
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
      ["Be Strong · Failed 3 tracks · another file has its name", formatDayMonth(at)],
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

function watching(watched: readonly number[], lacking: number): ArtistDetailView {
  return {
    ...MOCKUP,
    artist: {
      ...MOCKUP.artist,
      monitored: watched.length > 0,
      monitored_album_count: watched.length,
    },
    albums: MOCKUP.albums.map((album) => ({
      ...album,
      monitored: watched.includes(album.id),
      state: "available" as const,
    })),
    studio_albums_lacking: lacking,
  };
}

function serveWatching(watched: readonly number[]) {
  const albums = new Set(watched);
  server.use(
    http.get("/api/artists/1", () => HttpResponse.json(watching([...albums], 0))),
    http.patch<PathParams, UpdateArtistRequest>("/api/artists/1", async ({ request }) => {
      const { monitored } = await request.json();
      if (monitored !== false) {
        throw new Error("the page only ever stops the artist");
      }
      albums.clear();
      return HttpResponse.json({ ...MOCKUP.artist, monitored });
    }),
    http.patch<{ id: string }, SetAlbumMonitoredRequest>(
      "/api/artists/1/albums/:id",
      async ({ params, request }) => {
        const id = Number(params.id);
        const { monitored } = await request.json();
        if (monitored) {
          albums.add(id);
        } else {
          albums.delete(id);
        }
        return HttpResponse.json(makeAlbum({ id, monitored }));
      },
    ),
  );
  return {
    watched: () => [...albums].sort((a, b) => a - b),
    watch: (id: number) => albums.add(id),
  };
}

function serveStudioAlbums(lacking: number) {
  const studio = { lacking, monitored: 0, asked: [] as number[] };
  server.use(
    http.get("/api/artists/1", () => HttpResponse.json(watching([], studio.lacking))),
    http.post<PathParams, GetStudioAlbumsRequest>(
      "/api/artists/1/studio-albums",
      async ({ request }) => {
        const { albums } = await request.json();
        studio.asked.push(albums);
        if (albums !== studio.lacking) {
          return apiError(409, "conflict", "The number changed.");
        }
        studio.monitored += studio.lacking;
        studio.lacking = 0;
        return HttpResponse.json({ albums });
      },
    ),
  );
  return studio;
}

type User = ReturnType<typeof userEvent.setup>;

async function openMenu(user: User): Promise<(string | null)[]> {
  if (screen.queryByRole("menu") === null) {
    await user.click(screen.getByRole("button", { name: "More actions" }));
  }
  return within(await screen.findByRole("menu"))
    .getAllByRole("menuitem")
    .map((item) => item.textContent);
}

async function pickItem(user: User, name: string) {
  await openMenu(user);
  await user.click(screen.getByRole("menuitem", { name }));
}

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

    expect(await screen.findByText(`Downloading 1 album by ${NAME}`)).toBeInTheDocument();
  });

  it.each([
    ["another album downloads", "downloading" as const, true, true],
    ["nothing it watches lacks a track", "available" as const, false, false],
  ])("draws Search missing by the artist's albums while %s", async (_, state, missing, drawn) => {
    serveArtist({
      ...MOCKUP,
      artist: { ...MOCKUP.artist, state },
      albums: MOCKUP.albums.map((album) =>
        album.state === "missing" ? { ...album, monitored: missing } : album,
      ),
    });
    renderArtist();

    await loaded();
    expect(screen.queryAllByRole("button", { name: "Search missing" })).toHaveLength(drawn ? 1 : 0);
    expect(screen.getByRole("button", { name: "More actions" })).toBeInTheDocument();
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

    const header = within(screen.getByRole("banner"));
    expect(await header.findByRole("alert")).toHaveTextContent("No indexer is enabled.");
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

  it("draws the menu alone when nothing is missing", async () => {
    serveArtist(watching([], 0));
    renderArtist();

    await loaded();
    const menu = screen.getByRole("button", { name: "More actions" });
    expect(within(screen.getByRole("banner")).getAllByRole("button")).toEqual([menu]);
    expect(menu.previousElementSibling).toBe(screen.getByRole("link", { name: "Music" }));
  });

  it.each([
    ["both lines", [100, 101], 64, ["Stop watching 2 albums", "Get all studio albums (64 more)"]],
    ["one album watched, nothing to get", [100], 0, ["Stop watching 1 album"]],
    ["nothing watched, one to get", [], 1, ["Get all studio albums (1 more)"]],
    ["neither", [], 0, []],
  ])("leaves out each line that has nothing to act on: %s", async (_, watched, lacking, lines) => {
    const user = userEvent.setup();
    serveArtist(watching(watched, lacking));
    renderArtist();

    await loaded();
    expect(await openMenu(user)).toEqual([...lines, "Delete artist"]);
  });

  it("stops watching at once and watches exactly the same albums again on Undo", async () => {
    const user = userEvent.setup();
    const library = serveWatching([100, 104, 107]);
    const queryClient = clientHoldingHome();
    renderArtist({ queryClient });

    await loaded();
    await pickItem(user, "Stop watching 3 albums");
    expect(await screen.findByText("Stopped watching 3 albums")).toBeInTheDocument();
    expect(library.watched()).toEqual([]);
    expect(staleHomeReads(queryClient)).toEqual({ home: true, calendar: true });

    await user.click(screen.getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(library.watched()).toEqual([100, 104, 107]));
    await waitFor(async () => expect(await openMenu(user)).toContain("Stop watching 3 albums"));
  });

  it("watches again on Undo an album watched only since the page was read", async () => {
    const user = userEvent.setup();
    const library = serveWatching([100]);
    renderArtist();

    await loaded();
    library.watch(107);
    await pickItem(user, "Stop watching 1 album");
    expect(await screen.findByText("Stopped watching 2 albums")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Undo" }));

    await waitFor(() => expect(library.watched()).toEqual([100, 107]));
  });

  it("says how many albums an Undo could not watch again", async () => {
    const user = userEvent.setup();
    const library = serveWatching([100, 104]);
    renderArtist();

    await loaded();
    await pickItem(user, "Stop watching 2 albums");
    await screen.findByText("Stopped watching 2 albums");
    server.use(
      http.patch("/api/artists/1/albums/104", () => apiError(500, "internal", "disk full")),
    );
    await user.click(screen.getByRole("button", { name: "Undo" }));

    expect(await screen.findByText("Couldn't watch 1 of 2 albums again.")).toBeInTheDocument();
    expect(library.watched()).toEqual([100]);
  });

  it("shows a failed Stop watching under the header", async () => {
    const user = userEvent.setup();
    serveWatching([100]);
    server.use(http.patch("/api/artists/1", () => HttpResponse.error()));
    renderArtist();

    await loaded();
    await pickItem(user, "Stop watching 1 album");

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't stop watching the albums.",
    );
  });

  it("asks before it gets all studio albums, then says how many", async () => {
    const user = userEvent.setup();
    const studio = serveStudioAlbums(64);
    renderArtist();

    await loaded();
    await pickItem(user, "Get all studio albums (64 more)");
    const dialog = await screen.findByRole("dialog", { name: "Get 64 studio albums?" });
    expect(dialog).toHaveTextContent(
      `cider downloads every studio album by ${NAME} that you don't have in full.`,
    );
    const confirm = within(dialog).getByRole("button", { name: "Get 64 albums" });
    expect(confirm).not.toHaveClass("bg-destructive");
    expect(studio.asked).toEqual([]);
    await user.click(confirm);

    expect(await screen.findByText(`Getting 64 albums by ${NAME}`)).toBeInTheDocument();
    expect(studio.asked).toEqual([64]);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByRole("button", { name: "More actions" })).toHaveFocus();
  });

  it("gets no more studio albums than its question named, also from a stale page", async () => {
    const user = userEvent.setup();
    const studio = serveStudioAlbums(1);
    renderArtist();

    await loaded();
    studio.lacking = 66;
    await pickItem(user, "Get all studio albums (1 more)");
    const confirm = await within(await screen.findByRole("dialog")).findByRole("button", {
      name: /^Get \d+ albums?$/,
    });
    const named = Number(/\d+/.exec(confirm.textContent)?.[0]);
    await user.click(confirm);
    await screen.findByText(/^Getting|^Nothing left/);

    expect(studio.monitored).toBeLessThanOrEqual(named);
    expect(named).toBe(66);
  });

  it("asks again with the new number when it changed under the question", async () => {
    const user = userEvent.setup();
    const studio = serveStudioAlbums(1);
    renderArtist();

    await loaded();
    await pickItem(user, "Get all studio albums (1 more)");
    const confirm = await screen.findByRole("button", { name: "Get 1 album" });
    studio.lacking = 66;
    await user.click(confirm);

    const again = await screen.findByRole("dialog", { name: "Get 66 studio albums?" });
    expect(within(again).getByRole("alert")).toHaveTextContent(
      "This number changed; it was 1 when you were asked. Nothing was downloaded.",
    );
    expect(studio.monitored).toBe(0);
    expect(within(again).getByRole("button", { name: "Cancel" })).toHaveFocus();
    await user.click(within(again).getByRole("button", { name: "Get 66 albums" }));

    expect(await screen.findByText(`Getting 66 albums by ${NAME}`)).toBeInTheDocument();
    expect(studio.asked).toEqual([1, 66]);
  });

  it("says when nothing is left to get, asking nothing", async () => {
    const user = userEvent.setup();
    const studio = serveStudioAlbums(2);
    renderArtist();

    await loaded();
    studio.lacking = 0;
    await pickItem(user, "Get all studio albums (2 more)");

    const notice = await screen.findByText(`Nothing left to get by ${NAME}`);
    expect(notice.closest("[data-sonner-toast]")).not.toHaveAttribute("data-type", "success");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(studio.asked).toEqual([]);
  });

  it("says when the last albums were got under the question", async () => {
    const user = userEvent.setup();
    const studio = serveStudioAlbums(2);
    renderArtist();

    await loaded();
    await pickItem(user, "Get all studio albums (2 more)");
    const confirm = await screen.findByRole("button", { name: "Get 2 albums" });
    studio.lacking = 0;
    await user.click(confirm);

    expect(await screen.findByText(`Nothing left to get by ${NAME}`)).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows under the header that the number to get could not be read", async () => {
    const user = userEvent.setup();
    serveStudioAlbums(2);
    renderArtist();

    await loaded();
    server.use(
      http.get("/api/artists/1", () => apiError(503, "unavailable", "Music is off."), {
        once: true,
      }),
    );
    await pickItem(user, "Get all studio albums (2 more)");

    expect(await screen.findByRole("alert")).toHaveTextContent("Music is off.");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("gets nothing when the question is cancelled", async () => {
    const user = userEvent.setup();
    serveArtist(watching([], 1));
    renderArtist();

    await loaded();
    await pickItem(user, "Get all studio albums (1 more)");
    const dialog = await screen.findByRole("dialog", { name: "Get 1 studio album?" });
    expect(within(dialog).getByRole("button", { name: "Get 1 album" })).toBeEnabled();
    // No studio-albums stub: a request would fail the test.
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("keeps a failed Get all in its dialog", async () => {
    const user = userEvent.setup();
    serveArtist(watching([], 2));
    server.use(
      http.post("/api/artists/1/studio-albums", () =>
        apiError(503, "unavailable", "Music is off."),
      ),
    );
    renderArtist();

    await loaded();
    await pickItem(user, "Get all studio albums (2 more)");
    await user.click(await screen.findByRole("button", { name: "Get 2 albums" }));
    expect(await within(screen.getByRole("dialog")).findByRole("alert")).toHaveTextContent(
      "Music is off.",
    );
    await user.click(screen.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it.each([
    [8, "its 8 releases"],
    [1, "its release"],
  ])("counts releases in the delete dialog: %i", async (count, counted) => {
    const user = userEvent.setup();
    serveArtist({ ...MOCKUP, albums: MOCKUP.albums.slice(0, count) });
    renderArtist();

    await loaded();
    await pickItem(user, "Delete artist");

    expect(await screen.findByRole("dialog", { name: `Delete ${NAME}?` })).toHaveTextContent(
      `${NAME}, ${counted} and their history leave cider.`,
    );
  });

  it("deletes the artist from its menu and returns to Music", async () => {
    stubDesktop();
    const user = userEvent.setup();
    serveArtist();
    server.use(http.delete("/api/artists/1", () => new HttpResponse(null, { status: 204 })));
    renderArtist();

    await loaded();
    await user.click(screen.getByRole("button", { name: "More actions" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete artist" }));
    const dialog = await screen.findByRole("dialog", { name: `Delete ${NAME}?` });
    await user.click(within(dialog).getByRole("button", { name: "Delete artist" }));

    expect(await screen.findByText("Music page")).toBeInTheDocument();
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
    renderArtist({ queryClient });

    await loaded();
    await user.click(screen.getByRole("button", { name: "More actions" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete artist" }));
    const dialog = await screen.findByRole("dialog", { name: `Delete ${NAME}?` });
    await user.click(within(dialog).getByRole("button", { name: "Delete artist" }));
    await screen.findByText("Music page");
    await screen.findByText(`Deleted “${NAME}”`);

    expect({ reads: artist.reads, stale: staleHomeReads(queryClient) }).toEqual({
      reads: readsAtDelete,
      stale: { home: true, calendar: true },
    });
  });

  it("draws the phone's Search missing alone in its row, under the menu", async () => {
    serveArtist();
    renderArtist();

    await loaded();
    const search = screen.getByRole("button", { name: "Search missing" });
    const menu = screen.getByRole("button", { name: "More actions" });
    expect(search).toHaveClass("min-h-11");
    expect(menu).toHaveClass("size-11");
    expect(within(screen.getByRole("banner")).getAllByRole("button")).toEqual([menu, search]);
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
