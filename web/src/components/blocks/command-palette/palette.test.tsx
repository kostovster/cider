import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";
import { http, HttpResponse } from "msw";

import type { ArtistCandidateView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop } from "@/test/music";
import { Location } from "@/test/where";
import {
  apiError,
  makeAlbumListItem,
  makeArtist,
  makeMovie,
  makeOdysseyCandidates,
  makeOdysseyMovie,
  makeReleaseSearch,
  makeReleaseView,
  makeSeriesView,
} from "@/test/fixtures";
import { useUiStore } from "@/store";
import { useAnchorHighlight } from "@/hooks/useAnchorHighlight";
import { CommandPaletteBody, CommandPalette } from "@/components/blocks/command-palette/palette";

// Default: every backend returns empty so a test opts into the data it needs.
function stubEmpty() {
  server.use(
    http.get("/api/movies", () => HttpResponse.json([])),
    http.get("/api/series", () => HttpResponse.json([])),
    http.get("/api/movies/lookup", () => HttpResponse.json([])),
    http.get("/api/series/lookup", () => HttpResponse.json([])),
  );
}

function renderBody(initialEntries: string[] = ["/admin/movies"]) {
  const onClose = vi.fn();
  const utils = renderWithProviders(
    <>
      <Routes>
        <Route
          path="/admin/*"
          element={
            <>
              <CommandPaletteBody onClose={onClose} />
              <Location />
            </>
          }
        />
      </Routes>
      <Toaster />
    </>,
    initialEntries,
  );
  return { onClose, ...utils };
}

function renderPalette() {
  return renderWithProviders(<CommandPalette />, ["/admin/movies"]);
}

function groupNames(): string[] {
  return screen
    .getAllByRole("group")
    .map((g) => g.getAttribute("aria-labelledby") ?? "")
    .map((id) => document.getElementById(id)?.textContent ?? "");
}

function MediaServersPage() {
  useAnchorHighlight();
  return (
    <>
      <button type="button">Opener</button>
      <section id="metadata" tabIndex={-1} aria-label="Metadata" />
    </>
  );
}

// The admin shell's order: the page outlet, then the palette host.
function renderSettingsPage() {
  return renderWithProviders(
    <Routes>
      <Route
        path="/admin/*"
        element={
          <>
            <MediaServersPage />
            <CommandPalette />
            <Location />
          </>
        }
      />
    </Routes>,
    ["/admin/settings/plex"],
  );
}

const ARTIST_CANDIDATE: ArtistCandidateView = {
  name: "Portishead",
  mb_id: "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11",
  library: null,
};

// Answers a music search only for the `q` the palette is expected to send.
function stubMusic(q: string, artists: unknown[], albums: unknown[]) {
  server.use(
    http.get("/api/artists", ({ request }) =>
      HttpResponse.json(new URL(request.url).searchParams.get("q") === q ? artists : []),
    ),
    http.get("/api/albums", ({ request }) =>
      HttpResponse.json(new URL(request.url).searchParams.get("q") === q ? albums : []),
    ),
  );
}

beforeEach(() => {
  // The music backends answer empty unless a test opts into music data.
  server.use(
    http.get("/api/artists", () => HttpResponse.json([])),
    http.get("/api/albums", () => HttpResponse.json([])),
    http.get("/api/artists/lookup", () => HttpResponse.json([])),
  );
  useUiStore.getState().closeAddModal();
  useUiStore.getState().setCommandPaletteOpen(false);
});
afterEach(() => {
  useUiStore.getState().closeAddModal();
  useUiStore.getState().setCommandPaletteOpen(false);
});

describe("CommandPalette open/close", () => {
  it("renders the body when the store flag is open and closes via Escape", async () => {
    stubEmpty();
    const user = userEvent.setup();
    useUiStore.getState().setCommandPaletteOpen(true);
    renderPalette();

    expect(await screen.findByPlaceholderText(/Search library/)).toBeInTheDocument();

    await user.keyboard("{Escape}");
    await waitFor(() => expect(useUiStore.getState().commandPaletteOpen).toBe(false));
  });

  it("renders nothing while the store flag is closed", () => {
    stubEmpty();
    renderPalette();
    expect(screen.queryByPlaceholderText(/Search library/)).not.toBeInTheDocument();
  });
});

describe("CommandPalette empty-query state", () => {
  it("shows the page and action commands and is never a blank panel", () => {
    stubEmpty();
    renderBody();

    expect(screen.getByRole("option", { name: "Home" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Movies" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Add movie…" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Add series…" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Search releases…" })).toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Toggle theme" })).toBeInTheDocument();
  });

  it("navigates to the operator's Account page from the page commands", async () => {
    stubEmpty();
    const user = userEvent.setup();
    const { onClose } = renderBody();

    await user.click(screen.getByRole("option", { name: "Account" }));

    expect(onClose).toHaveBeenCalled();
    await waitFor(() =>
      expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\/settings\/account$/),
    );
  });

  it("opens the Add movie search from its action", async () => {
    stubEmpty();
    const user = userEvent.setup();
    renderBody();

    await user.click(screen.getByRole("option", { name: "Add movie…" }));
    expect(useUiStore.getState().addTitleModal).toEqual({
      step: "search",
      kind: "movie",
      query: "",
    });
  });
});

describe("CommandPalette, R2-06: the library first, TMDB and MusicBrainz on request", () => {
  function stubOdyssey() {
    const lookups: string[] = [];
    const { movies, series } = makeOdysseyCandidates();
    server.use(
      http.get("/api/movies", ({ request }) =>
        HttpResponse.json(
          new URL(request.url).searchParams.get("title") === "odyssey" ||
            !new URL(request.url).searchParams.has("title")
            ? [makeOdysseyMovie()]
            : [],
        ),
      ),
      http.get("/api/series", () => HttpResponse.json([])),
      http.get("/api/movies/lookup", () => {
        lookups.push("movies");
        return HttpResponse.json(movies);
      }),
      http.get("/api/series/lookup", () => {
        lookups.push("series");
        return HttpResponse.json(series);
      }),
      http.get("/api/artists/lookup", () => {
        lookups.push("artists");
        return HttpResponse.json([ARTIST_CANDIDATE]);
      }),
      http.get("/api/albums/lookup", () => {
        lookups.push("albums");
        return HttpResponse.json([]);
      }),
    );
    return lookups;
  }

  it("lists the library as you type and asks TMDB and MusicBrainz nothing", async () => {
    const lookups = stubOdyssey();
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "odyssey");

    const library = await screen.findByRole("group", { name: "Library" });
    const row = await within(library).findByRole("option", { name: /The Odyssey/ });
    expect(row).toHaveTextContent("The OdysseyMovie · 2026Available");
    expect(groupNames()[0]).toBe("Library");
    const tmdb = screen.getByRole("option", { name: /Search TMDB for “odyssey”/ });
    expect(tmdb).toHaveTextContent("Movies and series");
    expect(tmdb).toHaveAttribute("aria-selected", "true");
    expect(
      screen.getByRole("option", { name: /Search MusicBrainz for “odyssey”/ }),
    ).toHaveTextContent("Artists and albums");
    expect(lookups).toEqual([]);
  });

  it("loads a row's artwork through the artwork proxy, never from its origin", async () => {
    stubEmpty();
    server.use(
      http.get("/api/movies", () =>
        HttpResponse.json([
          makeMovie({ title: "The Odyssey", poster_url: "https://image.tmdb.org/t/p/w500/o.jpg" }),
        ]),
      ),
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "odyssey");

    const row = await screen.findByRole("option", { name: /The Odyssey/ });
    const img = row.querySelector("img");
    expect(img).toHaveAttribute(
      "src",
      `/api/artwork?url=${encodeURIComponent("https://image.tmdb.org/t/p/w92/o.jpg")}`,
    );
  });

  it("asks TMDB once its row is chosen, and marks the title the library holds by its id", async () => {
    const lookups = stubOdyssey();
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "odyssey");
    await user.click(await screen.findByRole("option", { name: /Search TMDB for “odyssey”/ }));

    const tmdb = await screen.findByRole("group", {
      name: /^TMDB · movies and series.*4 results$/,
    });
    expect(
      within(tmdb)
        .getAllByRole("option")
        .map((o) => o.textContent),
    ).toEqual([
      "2001: A Space OdysseyMovie · 1968Add",
      "The OdysseyMovie · 2026In library",
      "The OdysseySeries · 1997Add",
      "Odyssey 5Series · 2002Add",
    ]);
    expect(within(tmdb).getAllByRole("option")[0]).toHaveAttribute("aria-selected", "true");
    expect(lookups.sort()).toEqual(["movies", "series"]);
    // MusicBrainz stays a row, still on request.
    expect(screen.getByRole("option", { name: /Search MusicBrainz for/ })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: /Search TMDB for/ })).toBeNull();
  });

  it("does not hide a same-titled title the library lacks (B-79)", async () => {
    stubOdyssey();
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "odyssey");
    await user.click(await screen.findByRole("option", { name: /Search TMDB for “odyssey”/ }));

    // The library holds the 2026 movie; the 1997 series of the same title is
    // another title, so it stays addable.
    const tmdb = await screen.findByRole("group", { name: /^TMDB/ });
    const series = await within(tmdb).findByRole("option", { name: /The Odyssey.*Series · 1997/ });
    expect(series).toHaveTextContent("Add");
  });

  it("opens the Add dialog on the chosen candidate", async () => {
    stubOdyssey();
    const user = userEvent.setup();
    const { onClose } = renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "odyssey");
    await user.click(await screen.findByRole("option", { name: /Search TMDB for “odyssey”/ }));
    await user.click(await screen.findByRole("option", { name: /2001: A Space Odyssey/ }));

    expect(onClose).toHaveBeenCalled();
    expect(useUiStore.getState().addTitleModal).toEqual({
      step: "add",
      pick: {
        kind: "movie",
        candidate: {
          title: "2001: A Space Odyssey",
          tmdb_id: 62,
          year: 1968,
          poster_url: null,
          library: null,
        },
      },
    });
    // No `?q=` reaches the URL, where the Series list reads it as its filter.
    expect(screen.getByTestId("location")).not.toHaveTextContent("q=");
  });

  it("opens the held title instead of adding it again", async () => {
    stubOdyssey();
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "odyssey");
    await user.click(await screen.findByRole("option", { name: /Search TMDB for “odyssey”/ }));
    const tmdb = await screen.findByRole("group", { name: /^TMDB/ });
    await user.click(await within(tmdb).findByRole("option", { name: /In library/ }));

    await waitFor(() =>
      expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\/movies\/4$/),
    );
    expect(useUiStore.getState().addTitleModal).toBeNull();
  });

  it("asks MusicBrainz on request and marks an artist the library holds by its MBID", async () => {
    const lookups = stubOdyssey();
    stubMusic("portishead", [], []);
    server.use(
      http.get("/api/artists", ({ request }) =>
        HttpResponse.json(
          new URL(request.url).searchParams.has("q")
            ? []
            : [makeArtist({ id: 4, name: "Portishead (band)", mb_id: ARTIST_CANDIDATE.mb_id })],
        ),
      ),
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "portishead");
    await user.click(
      await screen.findByRole("option", { name: /Search MusicBrainz for “portishead”/ }),
    );

    const musicbrainz = await screen.findByRole("group", {
      name: /^MusicBrainz · artists and albums/,
    });
    expect(
      await within(musicbrainz).findByRole("option", { name: /Portishead/ }),
    ).toHaveTextContent("PortisheadArtistIn library");
    expect(lookups.sort()).toEqual(["albums", "artists"]);
  });

  it("asks again for a new query", async () => {
    const lookups = stubOdyssey();
    const user = userEvent.setup();
    renderBody();
    const input = screen.getByPlaceholderText(/Search library/);

    await user.type(input, "odyssey");
    await user.click(await screen.findByRole("option", { name: /Search TMDB for “odyssey”/ }));
    await screen.findByRole("group", { name: /^TMDB/ });
    await user.type(input, " 5");

    expect(
      await screen.findByRole("option", { name: /Search TMDB for “odyssey 5”/ }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: /^TMDB/ })).toBeNull();
    expect(lookups.sort()).toEqual(["movies", "series"]);
  });

  it("keeps a TMDB failure in its group, the library still listed", async () => {
    stubOdyssey();
    server.use(
      http.get("/api/movies/lookup", () => apiError(502, "upstream", "TMDB did not answer.")),
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "odyssey");
    await user.click(await screen.findByRole("option", { name: /Search TMDB for “odyssey”/ }));

    const tmdb = await screen.findByRole("group", { name: /^TMDB/ });
    expect(await within(tmdb).findByText("TMDB did not answer.")).toBeInTheDocument();
    expect(within(tmdb).getByRole("button", { name: "Retry" })).toBeInTheDocument();
    const library = await screen.findByRole("group", { name: "Library" });
    expect(await within(library).findByText("The Odyssey")).toBeInTheDocument();
  });

  it("offers no MusicBrainz search while the music library is off", async () => {
    stubEmpty();
    server.use(
      http.get("/api/artists", () => apiError(503, "unavailable", "music library disabled")),
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "dune");

    expect(await screen.findByRole("option", { name: /Search TMDB for/ })).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.queryByRole("option", { name: /Search MusicBrainz for/ })).toBeNull(),
    );
    expect(screen.queryByText("Couldn't search your library.")).not.toBeInTheDocument();
  });

  it("is a full-screen sheet with Cancel on the phone, and a 640 px dialog from lg", async () => {
    stubEmpty();
    act(() => useUiStore.getState().setCommandPaletteOpen(true));
    const user = userEvent.setup();
    const { unmount } = renderPalette();

    const sheet = await screen.findByRole("dialog");
    expect(sheet).toHaveClass("h-dvh");
    await user.click(within(sheet).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(useUiStore.getState().commandPaletteOpen).toBe(false));
    unmount();

    stubDesktop();
    act(() => useUiStore.getState().setCommandPaletteOpen(true));
    renderPalette();
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveClass("sm:max-w-160");
    expect(within(dialog).queryByRole("button", { name: "Cancel" })).toBeNull();
    expect(within(dialog).getByText("move")).toBeInTheDocument();
  });
});

describe("CommandPalette library", () => {
  it("lists library artists and albums, an album with its artist and year", async () => {
    stubEmpty();
    stubMusic(
      "radio",
      [makeArtist({ id: 3, name: "Radiohead" })],
      [makeAlbumListItem({ id: 11, title: "Radio K.A.O.S.", artist_name: "Roger Waters" })],
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "radio");

    const library = await screen.findByRole("group", { name: "Library" });
    expect((await within(library).findAllByRole("option")).map((o) => o.textContent)).toEqual([
      "RadioheadArtist",
      "Radio K.A.O.S.Album · Roger Waters · 2007Complete",
    ]);
  });

  it("reads a library hit's status as its list does", async () => {
    stubEmpty();
    stubMusic(
      "house",
      [
        makeArtist({
          id: 3,
          name: "House of Om",
          state: "available",
          held_album_count: 18,
          complete_album_count: 17,
        }),
      ],
      [
        makeAlbumListItem({
          id: 11,
          title: "House of Om",
          artist_name: "Kaskade",
          released_at: "2005-01-01T00:00:00Z",
          monitored: false,
          state: "upcoming",
          track_count: 0,
          have_track_count: 0,
        }),
      ],
    );
    server.use(
      http.get("/api/series", () =>
        HttpResponse.json([
          makeSeriesView({
            title: "House of the Dragon",
            year: 2022,
            monitored: false,
            downloaded_episodes: 1,
            total_episodes: 18,
          }),
        ]),
      ),
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "house");

    const library = await screen.findByRole("group", { name: "Library" });
    expect((await within(library).findAllByRole("option")).map((o) => o.textContent)).toEqual([
      "House of the DragonSeries · 20221 of 18 episodes",
      "House of OmArtist17 of 18 complete",
      "House of OmAlbum · Kaskade · 2005Not in library",
    ]);
  });

  it.each([
    ["Radiohead", /^\/admin\/artists\/3$/],
    ["Radio K.A.O.S.", /^\/admin\/albums\/11$/],
  ])("opens %s's detail route from its library row", async (title, path) => {
    stubEmpty();
    stubMusic(
      "radio",
      [makeArtist({ id: 3, name: "Radiohead" })],
      [makeAlbumListItem({ id: 11, title: "Radio K.A.O.S.", artist_id: 5 })],
    );
    const user = userEvent.setup();
    const { onClose } = renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "radio");
    await user.click(await screen.findByText(title));

    expect(onClose).toHaveBeenCalled();
    await waitFor(() => expect(screen.getByTestId("location")).toHaveTextContent(path));
  });

  it("asks the server for at most eight albums", async () => {
    stubEmpty();
    const limits: Array<string | null> = [];
    server.use(
      http.get("/api/albums", ({ request }) => {
        limits.push(new URL(request.url).searchParams.get("limit"));
        return HttpResponse.json([makeAlbumListItem({ id: 1, title: "Live 1" })]);
      }),
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "live");

    const library = await screen.findByRole("group", { name: "Library" });
    expect(await within(library).findByText("Live 1")).toBeInTheDocument();
    expect(new Set(limits)).toEqual(new Set(["8"]));
  });

  it("navigates to the detail route when a movie row is selected", async () => {
    server.use(
      http.get("/api/movies", () =>
        HttpResponse.json([makeMovie({ id: 42, title: "Arrival", year: 2016 })]),
      ),
      http.get("/api/series", () => HttpResponse.json([])),
    );
    const user = userEvent.setup();
    const { onClose } = renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "arrival");
    await user.click(await screen.findByText("Arrival"));

    expect(onClose).toHaveBeenCalled();
    await waitFor(() =>
      expect(screen.getByTestId("location")).toHaveTextContent("/admin/movies/42"),
    );
  });

  it.each([
    ["the album search", "/api/albums", 500],
    ["the artist search", "/api/artists", 500],
  ])("shows the library error with retry when %s fails", async (_case, route, status) => {
    stubEmpty();
    server.use(http.get(route, () => HttpResponse.json(null, { status })));
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "radio");

    const library = await screen.findByRole("group", { name: "Library" });
    expect(await within(library).findByText("Couldn't search your library.")).toBeInTheDocument();
    expect(within(library).getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("shows skeletons while the library lookups are in flight", async () => {
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("/api/movies", async () => {
        await gate;
        return HttpResponse.json([]);
      }),
      http.get("/api/series", () => HttpResponse.json([])),
    );
    const user = userEvent.setup();
    const { container } = renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "loading");

    await waitFor(() => expect(container.querySelector('[data-slot="skeleton"]')).toBeTruthy());
    release?.();
  });
});

describe("CommandPalette release affordance", () => {
  it("routes Search releases to the ReleasePicker query target (no /admin/search)", async () => {
    stubEmpty();
    server.use(
      http.get("/api/search", () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView({ title: "Dune.2021.2160p" })])),
      ),
      http.get("/api/indexers", () => HttpResponse.json([])),
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "search rel");
    await user.click(await screen.findByRole("option", { name: "Search releases…" }));

    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByRole("heading", { name: "Search releases" })).toBeInTheDocument();
    expect(await within(dialog).findByText("Dune.2021.2160p")).toBeInTheDocument();
    expect(screen.getByTestId("location")).not.toHaveTextContent("/admin/search");
  });
});

describe("CommandPalette settings group", () => {
  it("lists matching settings between the search results and the actions", async () => {
    server.use(
      http.get("/api/movies", () =>
        HttpResponse.json([makeMovie({ id: 5, title: "Plexus", year: 2020 })]),
      ),
      http.get("/api/series", () => HttpResponse.json([])),
    );
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "plex");

    await screen.findByText("Plexus");
    expect(groupNames()).toEqual(["Library", "", "Settings"]);
    const settings = screen.getByRole("group", { name: "Settings" });
    expect(
      within(settings)
        .getAllByRole("option")
        .map((o) => o.textContent),
    ).toEqual([
      "Plex serverMedia servers",
      "Plex tokenMedia servers",
      "Plex library sectionsMedia servers",
      "Watched-media cleanupLibrary",
      "Cleanup modeLibrary",
      "Cleanup scheduleLibrary",
    ]);
  });

  it("caps the Settings group at six hits", async () => {
    stubEmpty();
    const user = userEvent.setup();
    renderBody();

    // "tor" matches 12 settings.
    await user.type(screen.getByPlaceholderText(/Search library/), "tor");

    const settings = await screen.findByRole("group", { name: "Settings" });
    expect(
      within(settings)
        .getAllByRole("option")
        .map((o) => o.textContent),
    ).toEqual([
      "IndexersSources",
      "Add an indexerSources",
      "Download clientsDownloading",
      "Add a download clientDownloading",
      "After downloadDownloading",
      "Stop searching once upgrades are doneDownloading",
    ]);
  });

  it("shows no settings for a one-character query", async () => {
    stubEmpty();
    const user = userEvent.setup();
    renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "p");

    expect(await screen.findByRole("option", { name: /Search TMDB for “p”/ })).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Settings" })).not.toBeInTheDocument();
  });

  it("navigates to the setting's group anchor and closes", async () => {
    stubEmpty();
    const user = userEvent.setup();
    const { onClose } = renderBody();

    await user.type(screen.getByPlaceholderText(/Search library/), "remove failed");
    await user.click(await screen.findByRole("option", { name: /^Remove failed downloads/ }));

    expect(onClose).toHaveBeenCalled();
    await waitFor(() =>
      expect(screen.getByTestId("location")).toHaveTextContent(
        /^\/admin\/settings\/downloading#after-download$/,
      ),
    );
  });

  it("leaves focus on the setting's group, not on the element that opened the palette", async () => {
    stubEmpty();
    const user = userEvent.setup();
    renderSettingsPage();

    screen.getByRole("button", { name: "Opener" }).focus();
    act(() => useUiStore.getState().setCommandPaletteOpen(true));
    await user.type(await screen.findByPlaceholderText(/Search library/), "tmdb");
    await user.click(await screen.findByRole("option", { name: /^TMDB API key/ }));

    const group = screen.getByRole("region", { name: "Metadata" });
    await waitFor(() => expect(group).toHaveFocus());
    expect(screen.getByTestId("location")).toHaveTextContent("/admin/settings/plex#metadata");
    expect(useUiStore.getState().commandPaletteOpen).toBe(false);
  });
});

describe("CommandPalette keyboard nav", () => {
  it("moves the active row with arrow keys and fires the highlighted action on Enter", async () => {
    stubEmpty();
    const user = userEvent.setup();
    const { onClose } = renderBody();

    const input = screen.getByPlaceholderText(/Search library/);
    input.focus();
    // First option is highlighted by cmdk; ArrowDown moves to the next.
    await user.keyboard("{ArrowDown}{Enter}");
    // Selecting any nav/action row closes the palette.
    expect(onClose).toHaveBeenCalled();
  });
});
