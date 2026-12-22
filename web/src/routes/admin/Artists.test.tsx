import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import type { ArtistView, QueueItemView } from "@/lib/api";
import { apiError, makeArtist } from "@/test/fixtures";
import {
  MUSIC_MOCKUP,
  cellTexts,
  chipNames,
  htmlElement,
  mockupArtists,
  renderMusic,
  renderMusicInShell,
  serveArtists,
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
    serveArtists();
    renderMusic();

    await screen.findByText("Sun Ra");
    expect(chipNames()).toEqual(["All 409", "Missing 106", "Monitored 280", "Not monitored 129"]);
  });

  it("says how many monitored albums miss tracks across how many artists", async () => {
    stubDesktop();
    serveArtists();
    renderMusic();

    expect(
      await screen.findByText("194 monitored albums missing tracks across 106 artists"),
    ).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1, name: "Music" })).toBeInTheDocument();
  });

  it("reads the list once and never the albums, whatever the lens and the search", async () => {
    const loads = serveArtists();
    renderMusic();
    await screen.findByText("Sun Ra");

    await userEvent.click(screen.getByRole("radio", { name: /^Missing/ }));
    await userEvent.type(screen.getByRole("searchbox", { name: "Search artists" }), "sun");

    expect(screen.getByTestId("where")).toHaveTextContent("?lens=missing&q=sun REPLACE");
    expect(chipNames()).toEqual(["All 1", "Missing 1", "Monitored 1", "Not monitored 0"]);
    expect(screen.getByText("Sun Ra")).toBeInTheDocument();
    expect(screen.queryByText("20syl")).toBeNull();
    // An albums request has no handler here, which fails the test.
    expect(loads).toEqual([""]);
  });

  it("says what each artist holds on a phone row, monitored or not", async () => {
    serveArtists([
      ...mockupArtists("The 2 Bears", "20syl", "6th Borough Project", "Adam F", "Alligatorz"),
      makeArtist({ id: 900, name: "Zero 7", state: "available", album_count: 4, monitored: false }),
    ]);
    renderMusic();

    await screen.findByText("Zero 7");
    const rows = screen.getAllByRole("link").map((link) => {
      const copy = htmlElement(link.cloneNode(true) as Element);
      copy.querySelectorAll("[aria-hidden]").forEach((hidden) => hidden.remove());
      return [...copy.querySelectorAll("span > span.block, [data-visual-part]")].map(
        (part) => part.textContent,
      );
    });
    expect(rows).toEqual([
      ["The 2 Bears", "7 albums", "1 incomplete"],
      ["20syl", "7 albums", "Complete"],
      ["6th Borough Project", "2 albums · Not monitored", "Complete"],
      ["Adam F", "2 albums · Not monitored", "1 of 2 complete"],
      ["Alligatorz", "1 album", "Complete"],
      ["Zero 7", "No albums · Not monitored"],
    ]);
    expect(screen.getByText("1 incomplete")).toHaveClass("text-status-missing");
    expect(screen.getByText("1 of 2 complete")).toHaveClass("text-status-available");
  });

  it("files the phone artists under letter headers, # first, with the A–Z strip", async () => {
    const scrolled: string[] = [];
    vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) {
      scrolled.push(this.textContent ?? "");
    });
    serveArtists(mockupArtists("The 2 Bears", "Actraiser", "Blu", "Sun Ra"));
    renderMusic();
    await screen.findByText("Sun Ra");

    const headers = within(screen.getByRole("region", { name: "Artists" })).getAllByRole("heading");
    expect(headers.slice(0, 3).map((h) => h.textContent)).toEqual(["#", "A", "B"]);
    const first = screen.getAllByRole("link").map((link) => link.getAttribute("href"));
    expect(first[0]).toBe(`/admin/artists/${MUSIC_MOCKUP[0]?.id}`);

    await userEvent.click(screen.getByRole("button", { name: "S" }));
    expect(scrolled).toEqual(["S"]);
    vi.restoreAllMocks();
  });

  it("shows how many of an artist's releases are in the library", async () => {
    stubDesktop();
    serveArtists([
      ...mockupArtists("The 2 Bears", "20syl", "6th Borough Project"),
      makeArtist({ id: 900, name: "Actraiser", state: "available", album_count: 4 }),
    ]);
    renderMusic();

    const table = await screen.findByRole("table");
    expect(within(table).getAllByRole("row").slice(1).map(cellTexts)).toEqual([
      ["#"],
      ["The 2 Bears", "1 incomplete", "7 of 8"],
      ["20syl", "Complete", "7 of 7"],
      ["6th Borough ProjectNot monitored", "Complete", "2 of 3"],
      ["A"],
      ["Actraiser", "", "None"],
    ]);
    expect(within(table).getByText("None")).toHaveClass("text-muted-foreground");
  });

  it("offers no sort menu: the artists file under letters whatever ?sort= says", async () => {
    stubDesktop();
    serveArtists(mockupArtists("The 2 Bears", "The Allergies", "Alligatorz", "Blu", "Sun Ra"));
    renderMusic("/admin/artists?sort=imported");

    const table = await screen.findByRole("table");
    expect(
      within(table)
        .getAllByRole("row")
        .slice(1)
        .map((row) => cellTexts(row)[0]?.replace("Not monitored", "")),
    ).toEqual(["#", "The 2 Bears", "A", "The Allergies", "Alligatorz", "B", "Blu", "S", "Sun Ra"]);
    expect(screen.queryByRole("button", { name: /^Sort:/ })).toBeNull();
  });

  it("offers no sort menu on the phone either", async () => {
    serveArtists(mockupArtists("Sun Ra"));
    renderMusic("/admin/artists?sort=added");

    await screen.findByText("Sun Ra");
    expect(screen.queryByRole("button", { name: /^Sort:/ })).toBeNull();
    expect(
      within(screen.getByRole("region", { name: "Artists" })).getByRole("heading", { name: "S" }),
    ).toBeInTheDocument();
  });

  it.each([1024, 1440])(
    "shows the same three columns at %i px, the letter rows spanning them",
    async (width) => {
      stubWidth(width);
      serveArtists(mockupArtists("The 2 Bears"));
      renderMusic();

      const table = await screen.findByRole("table");
      expect(
        within(table)
          .getAllByRole("columnheader")
          .map((h) => h.textContent),
      ).toEqual(["Artist", "Status", "In library"]);
      expect(within(table).getByRole("cell", { name: "#" })).toHaveAttribute("colspan", "3");
    },
  );

  it("opens Add artist from the phone title row", async () => {
    serveArtists();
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
    serveArtists([
      makeArtist({ id: 7, name: "Downloading Artist", state: "downloading", album_count: 3 }),
    ]);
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

// Can misses one album, Bjork one beside the album downloading for her, Air three
// and Clutchy Hopkins two; Dido misses none.
function missingLibrary(): ArtistView[] {
  const missing = (...titles: string[]): Partial<ArtistView> => ({
    held_album_count: 4,
    complete_album_count: 4,
    missing_albums: titles.map((title, i) => ({ id: i + 1, title, missing_tracks: i + 1 })),
  });
  return [
    makeArtist({ id: 1, name: "Can", ...missing("Future Days") }),
    makeArtist({ id: 2, name: "Bjork", ...missing("Post"), state: "downloading" }),
    makeArtist({ id: 3, name: "Air", ...missing("10 000 Hz Legend", "Moon Safari", "Pocket") }),
    makeArtist({ id: 4, name: "Dido", ...missing(), state: "available", monitored: false }),
    makeArtist({ id: 5, name: "The Clutchy Hopkins", ...missing("Futility", "Here and Now") }),
  ];
}

describe("Music lists artists only", () => {
  it("draws no Artists/Albums tabs, and a stale ?tab=albums opens the artists", async () => {
    serveArtists(mockupArtists("Sun Ra"));
    renderMusic("/admin/artists?tab=albums");

    expect(await screen.findByText("Sun Ra")).toBeInTheDocument();
    expect(screen.getByRole("searchbox", { name: "Search artists" })).toBeInTheDocument();
    expect(screen.queryByRole("radio", { name: "Albums" })).toBeNull();
    expect(screen.queryByRole("radio", { name: "Artists" })).toBeNull();
  });

  it("names what is missing on the Missing lens, most missing albums first", async () => {
    serveArtists(missingLibrary());
    renderMusic("/admin/artists?lens=missing");

    await screen.findByText("Air");
    expect(chipNames()).toEqual(["All 5", "Missing 4", "Monitored 4", "Not monitored 1"]);
    const list = screen.getByRole("list", { name: "Artists" });
    expect(
      within(list)
        .getAllByRole("link")
        .map((link) => link.querySelector("span > span:last-child")?.textContent),
    ).toEqual([
      "10 000 Hz Legend, Moon Safari and 1 more",
      "Futility, Here and Now",
      "Post · 1 track missing",
      "Future Days · 1 track missing",
    ]);
    expect(within(list).queryByRole("heading")).toBeNull();
  });

  it("names it under the artist on the desktop too, with no letter rows", async () => {
    stubDesktop();
    serveArtists(missingLibrary());
    renderMusic("/admin/artists?lens=missing");

    const table = await screen.findByRole("table");
    expect(
      within(table)
        .getAllByRole("row")
        .slice(1)
        .map((row) => cellTexts(row)[0]),
    ).toEqual([
      "Air10 000 Hz Legend, Moon Safari and 1 more",
      "The Clutchy HopkinsFutility, Here and Now",
      "BjorkPost · 1 track missing",
      "CanFuture Days · 1 track missing",
    ]);
  });

  it("offers Search all N on the desktop Missing lens in place of Add artist", async () => {
    stubDesktop();
    serveArtists();
    renderMusic("/admin/artists?lens=missing");

    expect(await screen.findByRole("button", { name: "Search all 194" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Add artist" })).toBeNull();
  });

  it("shows the lenses with no count when the list cannot be read", async () => {
    serveArtists(() => apiError(500, "internal", "boom"));
    renderMusic();

    expect(await screen.findByText("boom")).toBeInTheDocument();
    expect(chipNames()).toEqual(["All", "Missing", "Monitored", "Not monitored"]);
  });
});
