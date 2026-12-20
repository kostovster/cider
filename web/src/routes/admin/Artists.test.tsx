import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { HttpResponse } from "msw";

import type { QueueItemView } from "@/lib/api";
import { apiError, makeAlbumListItem, makeArtist } from "@/test/fixtures";
import {
  MUSIC_MOCKUP,
  cellTexts,
  chipNames,
  mockupArtists,
  renderMusic,
  renderMusicInShell,
  serveMusicLists,
  stubDesktop,
  stubWidth,
} from "@/test/music";
import { useUiStore } from "@/store";

beforeEach(() => {
  useUiStore.getState().closeAddModal();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Music lists", () => {
  it("counts every lens of the artists from one load, as the mockup draws", async () => {
    serveMusicLists();
    renderMusic();

    await screen.findByText("Sun Ra");
    expect(chipNames()).toEqual(["All 409", "Missing 106", "Monitored 280", "Unmonitored 129"]);
  });

  it("says how many monitored albums miss tracks across how many artists", async () => {
    stubDesktop();
    serveMusicLists();
    renderMusic();

    expect(
      await screen.findByText("194 monitored albums missing tracks across 106 artists"),
    ).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1, name: "Music" })).toBeInTheDocument();
  });

  it("filters by lens and search on the client, replacing the URL, never loading again", async () => {
    const calls = serveMusicLists();
    renderMusic();
    await screen.findByText("Sun Ra");

    await userEvent.click(screen.getByRole("radio", { name: /^Missing/ }));
    await userEvent.type(screen.getByRole("searchbox", { name: "Search artists" }), "sun");

    expect(screen.getByTestId("where")).toHaveTextContent("?lens=missing&q=sun REPLACE");
    expect(chipNames()).toEqual(["All 1", "Missing 1", "Monitored 1", "Unmonitored 0"]);
    expect(screen.getByText("Sun Ra")).toBeInTheDocument();
    expect(screen.queryByText("20syl")).toBeNull();
    expect(calls).toEqual({ artists: 1, albums: 1 });
  });

  it("reads an artist's chip as the mockup words it", async () => {
    serveMusicLists(mockupArtists("The 2 Bears", "20syl", "6th Borough Project"));
    renderMusic();

    const bears = await screen.findByRole("link", { name: /The 2 Bears/ });
    expect(within(bears).getByText("1 incomplete")).toHaveClass("text-status-missing");
    expect(within(bears).getByText("8 albums")).toBeInTheDocument();
    const syl = screen.getByRole("link", { name: /20syl/ });
    expect(within(syl).getByText("Complete")).toHaveClass("text-status-available");
    const borough = screen.getByRole("link", { name: /6th Borough Project/ });
    expect(within(borough).getByText("Unmonitored")).toHaveClass("text-muted-foreground");
  });

  it("files the phone artists under letter headers, # first, with the A–Z strip", async () => {
    const scrolled: string[] = [];
    vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) {
      scrolled.push(this.textContent ?? "");
    });
    serveMusicLists(mockupArtists("The 2 Bears", "Actraiser", "Blu", "Sun Ra"));
    renderMusic();
    await screen.findByText("Sun Ra");

    const headers = within(screen.getByRole("region", { name: "Artists" })).getAllByRole("heading");
    expect(headers.slice(0, 3).map((h) => h.textContent)).toEqual(["#", "A", "B"]);
    const first = screen.getAllByRole("link").map((link) => link.getAttribute("href"));
    expect(first[0]).toBe(`/admin/artists/${MUSIC_MOCKUP.artists[0]?.id}`);

    await userEvent.click(screen.getByRole("button", { name: "S" }));
    expect(scrolled).toEqual(["S"]);
    vi.restoreAllMocks();
  });

  it("lists the desktop artists as a table with letter group rows", async () => {
    stubDesktop();
    serveMusicLists(mockupArtists("The 2 Bears", "20syl", "6th Borough Project", "Actraiser"));
    renderMusic();

    const table = await screen.findByRole("table");
    const rows = within(table).getAllByRole("row");
    expect(
      within(rows[0] as HTMLElement)
        .getAllByRole("columnheader")
        .map((h) => h.textContent),
    ).toEqual(["Artist", "Status", "Albums", "Monitored albums"]);
    expect(rows.slice(1, 6).map(cellTexts)).toEqual([
      ["#"],
      ["The 2 Bears", "1 incomplete", "8", "8 of 8"],
      ["20syl", "Complete", "7", "7 of 7"],
      ["6th Borough Project", "Unmonitored", "3", "None"],
      ["A"],
    ]);
  });

  it("offers no sort menu: the artists file under letters whatever ?sort= says", async () => {
    stubDesktop();
    serveMusicLists(mockupArtists("The 2 Bears", "Actraiser", "Blu", "Sun Ra"));
    renderMusic("/admin/artists?sort=imported");

    const table = await screen.findByRole("table");
    expect(
      within(table)
        .getAllByRole("row")
        .slice(1)
        .map((row) => cellTexts(row)[0]),
    ).toEqual(["#", "The 2 Bears", "A", "Actraiser", "B", "Blu", "S", "Sun Ra"]);
    expect(screen.queryByRole("button", { name: /^Sort:/ })).toBeNull();
  });

  it("offers no sort menu on the phone either", async () => {
    serveMusicLists(mockupArtists("Sun Ra"));
    renderMusic("/admin/artists?sort=added");

    await screen.findByText("Sun Ra");
    expect(screen.queryByRole("button", { name: /^Sort:/ })).toBeNull();
    expect(
      within(screen.getByRole("region", { name: "Artists" })).getByRole("heading", { name: "S" }),
    ).toBeInTheDocument();
  });

  it.each([
    [1024, ["Artist", "Status", "Monitored albums"], ["The 2 Bears", "1 incomplete", "8 of 8"]],
    [
      1280,
      ["Artist", "Status", "Albums", "Monitored albums"],
      ["The 2 Bears", "1 incomplete", "8", "8 of 8"],
    ],
  ])(
    "shows at %i px the columns %j, the letter rows spanning them",
    async (width, heads, bears) => {
      stubWidth(width);
      serveMusicLists(mockupArtists("The 2 Bears"));
      renderMusic();

      const table = await screen.findByRole("table");
      const rows = within(table).getAllByRole("row");
      expect(
        within(rows[0] as HTMLElement)
          .getAllByRole("columnheader")
          .map((h) => h.textContent),
      ).toEqual(heads);
      expect(within(rows[1] as HTMLElement).getByRole("cell")).toHaveAttribute(
        "colspan",
        String(heads.length),
      );
      expect(cellTexts(rows[2] as HTMLElement)).toEqual(bears);
    },
  );

  it("opens Add artist from the phone title row", async () => {
    serveMusicLists();
    renderMusic();
    await screen.findByText("Sun Ra");

    await userEvent.click(screen.getByRole("button", { name: "Add artist" }));

    expect(useUiStore.getState().addTitleModal).toEqual({
      step: "search",
      kind: "artist",
      query: "",
    });
  });
});

describe("Music in the shell", () => {
  it("shows an artist's live download percent from the queue socket", async () => {
    serveMusicLists({
      artists: [
        makeArtist({ id: 7, name: "Downloading Artist", state: "downloading", album_count: 3 }),
      ],
      albums: [],
    });
    const queue: QueueItemView[] = [
      {
        id: "h",
        name: "Album",
        client: "qbit",
        category: "music",
        progress: 0.42,
        state: { kind: "downloading" },
        size_bytes: 100,
        downloaded_bytes: 42,
        speed_bytes_per_sec: 0,
        save_path: "/data",
        artist_id: 7,
      },
    ];
    const sockets: { send: (data: string) => void }[] = [];
    renderMusicInShell("/admin/artists", (client) => sockets.push(client));

    await screen.findByRole("link", { name: /Downloading Artist/ });
    await waitFor(() => expect(sockets).toHaveLength(1));
    act(() => sockets[0]?.send(JSON.stringify({ type: "queue.update", payload: queue })));

    const row = screen.getByRole("link", { name: /Downloading Artist/ });
    expect(await within(row).findByText("Downloading 42%")).toHaveClass("text-status-downloading");
  });
});

// Bjork and Can miss one monitored album each, Air two; Bjork's served state is
// downloading, for her other album. Dido has every album, and Enya misses only an
// unmonitored one.
function missingLibrary() {
  const album = (id: number, artist: number, state: "missing" | "available" | "downloading") =>
    makeAlbumListItem({ id, artist_id: artist, state });
  return {
    artists: [
      makeArtist({ id: 1, name: "Can", sort_name: "Can", state: "missing" }),
      makeArtist({ id: 2, name: "Bjork", sort_name: "Bjork", state: "downloading" }),
      makeArtist({ id: 3, name: "Air", sort_name: "Air", state: "missing" }),
      makeArtist({ id: 4, name: "Dido", sort_name: "Dido", state: "available" }),
      makeArtist({ id: 5, name: "Enya", sort_name: "Enya", state: "missing", monitored: false }),
    ],
    albums: [
      album(1, 1, "missing"),
      album(2, 2, "missing"),
      album(3, 2, "downloading"),
      album(4, 3, "missing"),
      album(5, 3, "missing"),
      album(6, 4, "available"),
      makeAlbumListItem({ id: 7, artist_id: 5, state: "missing", monitored: false }),
    ],
  };
}

describe("Music lists artists only", () => {
  it("draws no Artists/Albums tabs, and a stale ?tab=albums opens the artists", async () => {
    serveMusicLists(mockupArtists("Sun Ra"));
    renderMusic("/admin/artists?tab=albums");

    expect(await screen.findByText("Sun Ra")).toBeInTheDocument();
    expect(screen.getByRole("searchbox", { name: "Search artists" })).toBeInTheDocument();
    expect(screen.queryByRole("radio", { name: "Albums" })).toBeNull();
    expect(screen.queryByRole("radio", { name: "Artists" })).toBeNull();
  });

  it("keeps on Missing the artists with a missing monitored album, most missing first", async () => {
    serveMusicLists(missingLibrary());
    renderMusic("/admin/artists?lens=missing");

    await screen.findByText("Air");
    expect(chipNames()).toEqual(["All 5", "Missing 3", "Monitored 4", "Unmonitored 1"]);
    const list = screen.getByRole("list", { name: "Artists" });
    expect(
      within(list)
        .getAllByRole("link")
        .map((link) => link.textContent),
    ).toEqual([
      expect.stringContaining("Air"),
      expect.stringContaining("Bjork"),
      expect.stringContaining("Can"),
    ]);
    expect(within(list).queryByRole("heading")).toBeNull();
  });

  it("lists the desktop Missing lens in that order with no letter rows", async () => {
    stubDesktop();
    serveMusicLists(missingLibrary());
    renderMusic("/admin/artists?lens=missing");

    const table = await screen.findByRole("table");
    expect(
      within(table)
        .getAllByRole("row")
        .slice(1)
        .map((row) => cellTexts(row)[0]),
    ).toEqual(["Air", "Bjork", "Can"]);
  });

  it("offers Search all N on the desktop Missing lens in place of Add artist", async () => {
    stubDesktop();
    serveMusicLists();
    renderMusic("/admin/artists?lens=missing");

    expect(await screen.findByRole("button", { name: "Search all 194" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Add artist" })).toBeNull();
  });

  it("shows on Missing a failed album read with a working Retry", async () => {
    let attempts = 0;
    serveMusicLists({
      ...missingLibrary(),
      albums: () => {
        attempts += 1;
        return attempts === 1
          ? apiError(500, "internal", "boom")
          : HttpResponse.json(missingLibrary().albums);
      },
    });
    renderMusic("/admin/artists?lens=missing");

    expect(await screen.findByText("boom")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Air")).toBeInTheDocument();
  });

  it("shows no Missing count while the album read has failed", async () => {
    serveMusicLists({
      artists: [makeArtist({ id: 1, name: "Can", sort_name: "Can", state: "missing" })],
      albums: () => apiError(500, "internal", "boom"),
    });
    renderMusic();

    expect(await screen.findByText("Can")).toBeInTheDocument();
    expect(chipNames()).toEqual(["All 1", "Missing", "Monitored 1", "Unmonitored 0"]);
  });

  it("shows the lenses with no count when the lists cannot be read", async () => {
    const failed = () => apiError(500, "internal", "boom");
    serveMusicLists({ artists: failed, albums: failed });
    renderMusic();

    expect(await screen.findByText("boom")).toBeInTheDocument();
    expect(chipNames()).toEqual(["All", "Missing", "Monitored", "Unmonitored"]);
  });
});
