import { beforeEach, describe, expect, it } from "vitest";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";

import { apiError, makeArtist, makeSeriesView } from "@/test/fixtures";
import { makeOdysseyCandidates, makeOdysseyMovie } from "@/test/mockups/add-title";
import { stubDesktop } from "@/test/music";
import {
  albumCandidate,
  albumHit,
  artistCandidate,
  expectAt,
  field,
  groupNames,
  movieCandidate,
  movieHit,
  optionsIn,
  renderOpenPalette,
  resetPalette,
  selectedRow,
  stubLibrary,
  stubMusicbrainz,
  stubTmdb,
} from "@/test/command-palette";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { Location } from "@/test/where";
import { useAnchorHighlight } from "@/hooks/useAnchorHighlight";
import { useUiStore } from "@/store";
import { CommandPalette } from "@/components/blocks/command-palette/palette";

function renderPalette() {
  return renderWithProviders(<CommandPalette />, ["/admin/movies"]);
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

beforeEach(resetPalette);

describe("CommandPalette open/close", () => {
  it("renders the body when the store flag is open and closes via Escape", async () => {
    const user = userEvent.setup();
    useUiStore.getState().setCommandPaletteOpen(true);
    renderPalette();

    expect(await screen.findByPlaceholderText(/Search library/)).toBeInTheDocument();

    await user.keyboard("{Escape}");
    await waitFor(() => expect(useUiStore.getState().commandPaletteOpen).toBe(false));
  });

  it("renders nothing while the store flag is closed", () => {
    renderPalette();
    expect(screen.queryByPlaceholderText(/Search library/)).not.toBeInTheDocument();
  });

  it("is a full-screen sheet with Cancel on the phone, and a 640 px dialog from lg", async () => {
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
  it("lists the library as you type and asks TMDB and MusicBrainz nothing", async () => {
    // No lookup is stubbed: one would fail the test.
    stubLibrary({
      odyssey: [
        { match: "words", held: true, title: { kind: "movie", ...makeOdysseyMovie() } },
        {
          match: "words",
          held: true,
          title: { kind: "artist", ...makeArtist({ id: 3, name: "Odyssey" }) },
        },
        albumHit({ id: 11, title: "Odyssey", artist_name: "Fischerspooner" }, { match: "words" }),
      ],
    });
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "odyssey");

    const library = await screen.findByRole("group", { name: "Library" });
    await within(library).findByRole("option", { name: /The Odyssey/ });
    expect(optionsIn(library)).toEqual([
      "The OdysseyMovie · 2026Available",
      "OdysseyArtist",
      "OdysseyAlbum · Fischerspooner · 2007Complete",
    ]);
    expect(groupNames()[0]).toBe("Library");
    expect(screen.getByRole("option", { name: /Search TMDB for “odyssey”/ })).toHaveTextContent(
      "Movies and series",
    );
    expect(
      screen.getByRole("option", { name: /Search MusicBrainz for “odyssey”/ }),
    ).toHaveTextContent("Artists and albums");
  });

  it("loads a row's artwork through the artwork proxy, never from its origin", async () => {
    stubLibrary({
      dune: [movieHit({ title: "Dune", poster_url: "https://image.tmdb.org/t/p/w500/o.jpg" })],
    });
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "dune");

    const row = await screen.findByRole("option", { name: /^Dune/ });
    expect(row.querySelector("img")).toHaveAttribute(
      "src",
      `/api/artwork?url=${encodeURIComponent("https://image.tmdb.org/t/p/w92/o.jpg")}`,
    );
  });

  it("reads a hit's status as its list does", async () => {
    stubLibrary({
      house: [
        {
          match: "starts",
          held: true,
          title: {
            kind: "series",
            ...makeSeriesView({
              title: "House of the Dragon",
              year: 2022,
              monitored: false,
              downloaded_episodes: 1,
              total_episodes: 18,
            }),
          },
        },
        {
          match: "starts",
          held: true,
          title: {
            kind: "artist",
            ...makeArtist({
              id: 3,
              name: "House of Om",
              state: "available",
              held_album_count: 18,
              complete_album_count: 17,
            }),
          },
        },
        albumHit(
          {
            id: 11,
            title: "House of Om",
            artist_name: "Kaskade",
            released_at: "2005-01-01T00:00:00Z",
            monitored: false,
            state: "upcoming",
            track_count: 0,
            have_track_count: 0,
          },
          { match: "starts", held: false },
        ),
      ],
    });
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "house");

    const library = await screen.findByRole("group", { name: "Library" });
    await within(library).findAllByRole("option");
    expect(optionsIn(library)).toEqual([
      "House of the DragonSeries · 20221 of 18 episodes",
      "House of OmArtist17 of 18 complete",
      "House of OmAlbum · Kaskade · 2005Not in library",
    ]);
  });

  it("shows skeletons while the library is searched, and nothing selected", async () => {
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get("/api/library/search", async () => {
        await gate;
        return HttpResponse.json([]);
      }),
    );
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "loading");

    await waitFor(() =>
      expect(screen.getByRole("dialog").querySelector('[data-slot="skeleton"]')).toBeTruthy(),
    );
    expect(selectedRow()).toBeNull();
    release?.();
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Search TMDB"));
  });
});

describe("CommandPalette, TMDB and MusicBrainz on request", () => {
  async function askTmdb(typed: string) {
    const user = userEvent.setup();
    const { onClose } = renderOpenPalette();
    await user.type(field(), typed);
    await user.click(await screen.findByRole("option", { name: /Search TMDB for/ }));
    const group = await screen.findByRole("group", { name: /^TMDB.*results?$/ });
    return { user, group, onClose };
  }

  async function askMusicbrainz(typed: string) {
    const user = userEvent.setup();
    renderOpenPalette();
    await user.type(field(), typed);
    await user.click(await screen.findByRole("option", { name: /Search MusicBrainz for/ }));
    const artists = await screen.findByRole("group", { name: /^MusicBrainz · artists.*results?$/ });
    const albums = await screen.findByRole("group", { name: /^MusicBrainz · albums.*results?$/ });
    return { user, artists, albums };
  }

  it("takes movies and series in turn, exact names first, and marks what the library has", async () => {
    const { movies, series } = makeOdysseyCandidates();
    const lookups = stubTmdb(movies, series);

    const { group } = await askTmdb("the odyssey");

    expect(group).toHaveAccessibleName("TMDB · movies and series4 results");
    expect(optionsIn(group)).toEqual([
      "The OdysseyMovie · 2026In library",
      "The OdysseySeries · 1997Add",
      "2001: A Space OdysseyMovie · 1968Add",
      "Odyssey 5Series · 2002Add",
    ]);
    expect(selectedRow()).toBe(within(group).getAllByRole("option")[0]);
    expect(lookups.sort()).toEqual(["movies", "series"]);
    expect(screen.getByRole("option", { name: /Search MusicBrainz for/ })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: /Search TMDB for/ })).toBeNull();
  });

  it("says Already added for a title with nothing on disk, and opens its page", async () => {
    stubTmdb([movieCandidate({ library: { id: 5, held: false } })]);

    const { user, group } = await askTmdb("silo");
    expect(optionsIn(group)).toEqual(["SiloMovie · 2020Already added"]);
    await user.keyboard("{Enter}");

    await expectAt("/admin/movies/5");
    expect(useUiStore.getState().addTitleModal).toBeNull();
  });

  it("asks again for new words", async () => {
    const lookups = stubTmdb([movieCandidate()]);

    const { user } = await askTmdb("silo");
    await user.type(field(), " 2");

    expect(await screen.findByRole("option", { name: /Search TMDB for “silo 2”/ })).toBeVisible();
    expect(screen.queryByRole("group", { name: /^TMDB/ })).toBeNull();
    expect(lookups.sort()).toEqual(["movies", "series"]);
  });

  it("keeps a TMDB failure in its group, the library still listed", async () => {
    stubTmdb([]);
    stubLibrary({ silo: [movieHit({ title: "Silo" })] });
    server.use(
      http.get("/api/movies/lookup", () => apiError(502, "upstream", "TMDB did not answer.")),
    );
    const user = userEvent.setup();
    renderOpenPalette();
    await user.type(field(), "silo");
    await user.click(await screen.findByRole("option", { name: /Search TMDB for/ }));

    const tmdb = await screen.findByRole("group", { name: /^TMDB/ });
    expect(await within(tmdb).findByText("TMDB did not answer.")).toBeInTheDocument();
    expect(within(tmdb).getByRole("button", { name: "Retry" })).toBeInTheDocument();
    expect(selectedRow()).toHaveTextContent("Silo");
  });

  it.each([
    ["movies", "Series", "SiloMovie · 2020Add", "/api/series/lookup"],
    ["series", "Movie", "SiloSeries · 2023Add", "/api/movies/lookup"],
  ])("lists the %s found when the other lookup failed", async (_found, failed, first, path) => {
    stubTmdb(
      [movieCandidate()],
      [{ title: "Silo", tmdb_id: 9, year: 2023, poster_url: null, library: null }],
    );
    let isDown = true;
    server.use(
      http.get(path, () =>
        isDown ? apiError(502, "upstream", "TMDB did not answer.") : HttpResponse.json([]),
      ),
    );

    const { user, group } = await askTmdb("silo");

    expect(optionsIn(group)).toEqual([first]);
    expect(selectedRow()).toBe(within(group).getByRole("option"));
    const notice = `${failed} search failed, so the results are partial.`;
    expect(within(group).getByText(notice)).toBeInTheDocument();
    isDown = false;
    await user.click(within(group).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(within(group).queryByText(notice)).toBeNull());
    expect(optionsIn(group)).toEqual([first]);
  });

  it("leads with the album when artist and title were typed", async () => {
    stubMusicbrainz(
      [artistCandidate({ name: "Discovery Daft" }), artistCandidate({ mb_id: "artist-2" })],
      [
        albumCandidate({ title: "Homework", mb_id: "album-2" }),
        albumCandidate({ library: { id: 8, held: true } }),
      ],
    );

    const { albums } = await askMusicbrainz("daft punk discovery");

    expect(groupNames().slice(0, 2)).toEqual([
      "MusicBrainz · albums2 results",
      "MusicBrainz · artists2 results",
    ]);
    expect(optionsIn(albums)).toEqual([
      "DiscoveryAlbum · Daft Punk · 2001In library",
      "HomeworkAlbum · Daft Punk · 2001Add",
    ]);
    expect(selectedRow()).toBe(within(albums).getAllByRole("option")[0]);
  });

  it("shows all artists on request, and goes on from there", async () => {
    stubMusicbrainz(
      Array.from({ length: 25 }, (_, i) =>
        artistCandidate({ name: `Discovery ${i + 1}`, mb_id: `artist-${i}` }),
      ),
      [],
    );

    const { user, artists, albums } = await askMusicbrainz("discovery");
    expect(optionsIn(artists)).toEqual([
      "Discovery 1ArtistAdd",
      "Discovery 2ArtistAdd",
      "Discovery 3ArtistAdd",
      "Show all 25 artists",
    ]);
    expect(within(albums).getByText("No album matched “discovery”.")).toBeInTheDocument();
    await user.keyboard("{ArrowDown}{ArrowDown}{ArrowDown}{Enter}");

    expect(within(artists).getAllByRole("option")).toHaveLength(25);
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Discovery 4"));
    await user.keyboard("{ArrowDown}");
    expect(selectedRow()).toHaveTextContent("Discovery 5");
  });

  it.each([
    ["TMDB", "Movies need a TMDB key", "Add TMDB key"],
    ["MusicBrainz", "Music needs a contact email", "Add MusicBrainz email"],
  ])("says what %s needs while its library is off", async (provider, need, action) => {
    const off = () => apiError(503, "unavailable", "library disabled");
    server.use(
      http.get("/api/movies/lookup", off),
      http.get("/api/series/lookup", off),
      http.get("/api/artists/lookup", off),
      http.get("/api/albums/lookup", off),
    );
    const user = userEvent.setup();
    const { onClose } = renderOpenPalette();
    await user.type(field(), "dune");
    await user.click(
      await screen.findByRole("option", { name: new RegExp(`Search ${provider} for`) }),
    );

    expect(await screen.findByText(need)).toBeInTheDocument();
    expect(screen.getAllByRole("link")).toHaveLength(1);
    screen.getByRole("link", { name: action }).focus();
    await user.keyboard("{Enter}");

    expect(onClose).toHaveBeenCalled();
    await expectAt("/admin/settings/plex#metadata");
  });
});

describe("CommandPalette settings group", () => {
  it("lists matching settings after the searches, and before them when one leads", async () => {
    stubLibrary({ plex: [movieHit({ title: "Plexus" }, { match: "starts" })] });
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "plex");
    await screen.findByText("Plexus");
    expect(groupNames()).toEqual(["Library", "", "Settings"]);
    expect(optionsIn(screen.getByRole("group", { name: "Settings" }))).toEqual([
      "Plex serverMedia servers",
      "Plex tokenMedia servers",
      "Plex library sectionsMedia servers",
      "Write names into songsLibrary",
      "Watched-media cleanupLibrary",
      "Cleanup modeLibrary",
    ]);

    await user.type(field(), " server");
    await waitFor(() => expect(groupNames()[0]).toBe("Settings"));
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Plex server"));
  });

  it("caps the Settings group at six hits", async () => {
    const user = userEvent.setup();
    renderOpenPalette();

    // "tor" matches 12 settings.
    await user.type(field(), "tor");

    const settings = await screen.findByRole("group", { name: "Settings" });
    expect(within(settings).getAllByRole("option")).toHaveLength(6);
  });

  it("shows no settings for a one-character query", async () => {
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "p");

    expect(await screen.findByRole("option", { name: /Search TMDB for “p”/ })).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Settings" })).not.toBeInTheDocument();
  });

  it("navigates to the setting's group anchor and closes", async () => {
    const user = userEvent.setup();
    const { onClose } = renderOpenPalette();

    await user.type(field(), "remove failed");
    await user.click(await screen.findByRole("option", { name: /^Remove failed downloads/ }));

    expect(onClose).toHaveBeenCalled();
    await expectAt("/admin/settings/downloading#after-download");
  });

  it("leaves focus on the setting's group, not on the element that opened the palette", async () => {
    const user = userEvent.setup();
    renderSettingsPage();

    screen.getByRole("button", { name: "Opener" }).focus();
    act(() => useUiStore.getState().setCommandPaletteOpen(true));
    await user.type(await screen.findByPlaceholderText(/Search library/), "tmdb");
    await user.click(await screen.findByRole("option", { name: /^TMDB API key/ }));

    const group = screen.getByRole("region", { name: "Metadata" });
    await waitFor(() => expect(group).toHaveFocus());
    await expectAt("/admin/settings/plex#metadata");
    expect(useUiStore.getState().commandPaletteOpen).toBe(false);
  });
});
