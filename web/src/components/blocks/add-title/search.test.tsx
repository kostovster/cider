import { afterEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { delay, http, HttpResponse } from "msw";

import {
  DUNE,
  OK_COMPUTER,
  openAddDialog,
  RADIOHEAD,
  stubLists,
  stubMusicLookups,
} from "@/test/add-title";
import {
  classesOf,
  expectCaption,
  expectText,
  FOCUS_VISIBLE,
  HOVER,
  surfaceOf,
} from "@/test/contrast";
import { apiError } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { server } from "@/test/server";
import { useUiStore } from "@/store";
import type { AddTitleKind } from "@/store/add-title";

const MOVIE_FIELD = "Search TMDB for a movie";
const MUSIC_FIELD = "Search MusicBrainz for an artist or album";

function openSearch(kind: AddTitleKind, query = "") {
  return openAddDialog({ step: "search", kind, query });
}

function stubMovies(answer: (typed: string) => unknown[]) {
  const asked: string[] = [];
  server.use(
    http.get("/api/movies/lookup", ({ request }) => {
      const typed = new URL(request.url).searchParams.get("query") ?? "";
      asked.push(typed);
      return HttpResponse.json(answer(typed));
    }),
  );
  return asked;
}

function names(): (string | null)[] {
  return within(screen.getByRole("dialog"))
    .getAllByRole("listitem")
    .map((row) => row.textContent);
}

afterEach(() => useUiStore.getState().closeAddModal());

describe("the Add dialog's search", () => {
  it.each([
    ["movie", "Add movie", MOVIE_FIELD],
    ["series", "Add series", "Search TMDB for a series"],
    ["artist", "Add artist or album", MUSIC_FIELD],
  ] as const)("opens on its field alone: %s", async (kind, title, field) => {
    openSearch(kind);

    const dialog = await screen.findByRole("dialog", { name: title });
    expect(within(dialog).getByRole("searchbox", { name: field })).toHaveFocus();
    expect(within(dialog).queryByRole("button", { name: "Search" })).toBeNull();
    expect(within(dialog).queryByRole("listitem")).toBeNull();
  });

  it("searches as you type, once per pause", async () => {
    const asked = stubMovies(() => [DUNE]);
    const user = userEvent.setup();
    openSearch("movie");

    await user.type(screen.getByRole("searchbox"), "dune");

    expect(await screen.findByRole("button", { name: /Dune: Part Two/ })).toHaveTextContent(
      "Dune: Part Two · 2024Paul Atreides unites with the Fremen.Add",
    );
    expect(asked).toEqual(["dune"]);
  });

  it("searches at once on Enter", async () => {
    const asked = stubMovies(() => [DUNE]);
    const user = userEvent.setup();
    openSearch("movie");

    await user.type(screen.getByRole("searchbox"), "dune{Enter}");
    await waitFor(() => expect(asked).toEqual(["dune"]), { timeout: 200 });
  });

  it("opens with the words it was given, searched at once", async () => {
    const asked = stubMovies(() => [DUNE]);
    openSearch("movie", "dune");

    expect(screen.getByRole("searchbox")).toHaveValue("dune");
    expect(await screen.findByRole("button", { name: /Dune: Part Two/ })).toBeVisible();
    expect(asked).toEqual(["dune"]);
  });

  it("keeps the last results while a longer word loads, and empties with the field", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/movies/lookup", async ({ request }) => {
        if (new URL(request.url).searchParams.get("query") !== "dune") {
          await delay("infinite");
        }
        return HttpResponse.json([DUNE]);
      }),
    );
    openSearch("movie", "dune");
    await screen.findByRole("button", { name: /Dune: Part Two/ });

    await user.type(screen.getByRole("searchbox"), " part{Enter}");
    expect(screen.getByRole("button", { name: /Dune: Part Two/ })).toBeVisible();
    expect(screen.queryByTestId("candidate-list-skeleton")).toBeNull();

    await user.clear(screen.getByRole("searchbox"));
    expect(screen.queryByRole("button", { name: /Dune: Part Two/ })).toBeNull();
  });

  it("says what matched nothing, never for words still searched", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/movies/lookup", async ({ request }) => {
        if (new URL(request.url).searchParams.get("query") !== "gladiatr") {
          await delay("infinite");
        }
        return HttpResponse.json([]);
      }),
    );
    openSearch("movie", "gladiatr");
    expect(await screen.findByText("Nothing matched “gladiatr”.")).toBeVisible();

    await user.type(screen.getByRole("searchbox"), "x{Enter}");

    expect(screen.getByTestId("candidate-list-skeleton")).toBeInTheDocument();
    expect(screen.queryByText(/Nothing matched/)).toBeNull();
  });

  it("puts what is named as typed first", async () => {
    stubMovies(() => [
      { ...DUNE, tmdb_id: 1, title: "My Silo", overview: null, year: null },
      { ...DUNE, tmdb_id: 2, title: "Silo", overview: null, year: null },
    ]);
    openSearch("movie", "silo");

    await screen.findByText("My Silo");
    expect(names()).toEqual(["SiloAdd", "My SiloAdd"]);
  });

  it("shows a failed lookup with Retry", async () => {
    const user = userEvent.setup();
    let calls = 0;
    server.use(
      http.get("/api/movies/lookup", () => {
        calls += 1;
        return calls === 1
          ? apiError(502, "upstream", "TMDB did not answer.")
          : HttpResponse.json([DUNE]);
      }),
    );
    openSearch("movie", "dune");

    expect(await screen.findByText("TMDB did not answer.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Retry" }));

    expect(await screen.findByRole("button", { name: /Dune: Part Two/ })).toBeVisible();
  });

  it.each([
    ["movie", "/api/movies/lookup", "Movies need a TMDB key", "Add TMDB key"],
    ["series", "/api/series/lookup", "Series need a TMDB key", "Add TMDB key"],
    ["artist", "/api/artists/lookup", "Music needs a contact email", "Add MusicBrainz email"],
  ] as const)(
    "says what a library that is off needs, and its link closes the dialog: %s",
    async (kind, route, need, action) => {
      const user = userEvent.setup();
      const off = () => apiError(503, "unavailable", "library disabled");
      server.use(http.get(route, off), http.get("/api/albums/lookup", off));
      openSearch(kind, "alien");

      expect(await screen.findByText(need)).toBeInTheDocument();
      expect(screen.queryByText("library disabled")).toBeNull();
      expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
      await user.click(screen.getByRole("link", { name: action }));

      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect(screen.getByTestId("location")).toHaveTextContent("/admin/settings/plex#metadata");
    },
  );

  it("is a full-screen sheet with Cancel on the phone, and a 520 px dialog from lg", async () => {
    const user = userEvent.setup();
    const { unmount } = openSearch("movie");
    const sheet = await screen.findByRole("dialog");
    expect(sheet).toHaveClass("h-dvh");
    await user.click(within(sheet).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    unmount();

    stubDesktop();
    openSearch("movie");
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveClass("sm:max-w-130");
    expect(within(dialog).queryByRole("button", { name: "Cancel" })).toBeNull();
  });

  it("keeps a row's words at AA when hovered or focused", async () => {
    stubMovies(() => [DUNE]);
    openSearch("movie", "dune");
    const row = await screen.findByRole("button", { name: /Dune: Part Two/ });

    for (const variants of [HOVER, FOCUS_VISIBLE]) {
      for (const word of ["text-muted-foreground", "text-link"]) {
        expectCaption(`${word} in a row`, classesOf(row), word, surfaceOf(row), variants);
      }
    }
  });
});

describe("the Add dialog's music search", () => {
  const artists = Array.from({ length: 4 }, (_, i) => ({
    ...RADIOHEAD,
    mb_id: `artist-${i}`,
    name: `Radiohead ${i + 1}`,
  }));

  it("lists artists and albums under their headings, three and five of them", async () => {
    stubMusicLookups(
      artists,
      Array.from({ length: 6 }, (_, i) => ({
        ...OK_COMPUTER,
        mb_id: `album-${i}`,
        title: `Album ${i + 1}`,
      })),
    );
    const user = userEvent.setup();
    openSearch("artist", "radiohead");

    const artistRows = await screen.findByRole("region", { name: "Artists" });
    const albumRows = screen.getByRole("region", { name: "Albums" });
    expect(within(artistRows).getAllByRole("listitem")).toHaveLength(3);
    expect(within(albumRows).getAllByRole("listitem")).toHaveLength(5);
    expect(within(artistRows).getAllByRole("listitem")[0]).toHaveTextContent(
      "Radiohead 1GB · English rock bandAdd",
    );
    expect(within(albumRows).getAllByRole("listitem")[0]).toHaveTextContent(
      "Album 1 · 1997Radiohead · AlbumAdd",
    );

    await user.click(within(artistRows).getByRole("button", { name: "Show all 4 artists" }));

    expect(within(artistRows).getAllByRole("listitem")).toHaveLength(4);
    expect(within(artistRows).getByRole("button", { name: /Radiohead 4/ })).toHaveFocus();
  });

  it("leads with the album when artist and title were typed", async () => {
    stubMusicLookups([RADIOHEAD], [{ ...OK_COMPUTER, mb_id: "x", title: "Kid A" }, OK_COMPUTER]);
    openSearch("artist", "radiohead ok computer");

    await screen.findByRole("region", { name: "Albums" });
    expect(
      within(screen.getByRole("dialog"))
        .getAllByRole("heading", { level: 3 })
        .map((heading) => heading.textContent),
    ).toEqual(["Albums", "Artists"]);
    expect(names()[0]).toMatch(/^OK Computer/);
  });

  it("shows what one read found when the other failed, and says so", async () => {
    let isDown = true;
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([RADIOHEAD])),
      http.get("/api/albums/lookup", () =>
        isDown ? apiError(502, "upstream", "mb down") : HttpResponse.json([OK_COMPUTER]),
      ),
    );
    openSearch("artist", "radiohead");

    expect(await screen.findByRole("button", { name: /Radiohead/ })).toBeVisible();
    const note = screen.getByRole("alert");
    expect(note).toHaveTextContent("Album search failed, so the results are partial.");
    expectText("partial results", classesOf(note), surfaceOf(note));
    isDown = false;
    await userEvent.setup().click(within(note).getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("button", { name: /OK Computer/ })).toBeVisible();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("a title the library has", () => {
  it.each([
    [{ id: 42, held: true }, "In library"],
    [{ id: 42, held: false }, "Already added"],
  ])("reads what is there and opens its page: %o", async (library, word) => {
    // No add is stubbed: one would fail the test.
    stubLists();
    stubMovies(() => [{ ...DUNE, library }]);
    const user = userEvent.setup();
    openSearch("movie", "dune");

    const row = await screen.findByRole("button", { name: new RegExp(`Dune.*${word}`) });
    await user.click(row);

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByTestId("location")).toHaveTextContent("/admin/movies/42");
  });
});
