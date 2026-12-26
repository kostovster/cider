import { beforeEach, describe, expect, it } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { delay, http, HttpResponse } from "msw";

import { stubLists } from "@/test/add-title";
import { holdClosing } from "@/test/closing";
import { apiError } from "@/test/fixtures";
import {
  albumHit,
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
  stubTmdb,
} from "@/test/command-palette";
import { stubDesktop } from "@/test/music";
import { server } from "@/test/server";
import { useUiStore } from "@/store";

beforeEach(resetPalette);

describe("CommandPalette with nothing typed", () => {
  it("lists every page and action, the first selected", async () => {
    renderOpenPalette();

    expect(optionsIn(screen.getByRole("group", { name: "Go to" }))).toEqual([
      "Home",
      "Movies",
      "Series",
      "Music",
      "Requests",
      "Downloads",
      "Scan review",
      "Settings",
      "Account",
      "Add movie…",
      "Add series…",
      "Add artist or album…",
      "Toggle theme",
    ]);
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Home"));
  });

  it.each([
    ["Downloads", "/admin/downloads"],
    ["Scan review", "/admin/library/review"],
    ["Account", "/admin/settings/account"],
  ])("opens %s", async (name, path) => {
    const user = userEvent.setup();
    const { onClose } = renderOpenPalette();

    await user.click(screen.getByRole("option", { name }));

    expect(onClose).toHaveBeenCalled();
    await expectAt(path);
  });

  it("moves with the arrow keys and runs the selected row on Enter", async () => {
    const user = userEvent.setup();
    renderOpenPalette();
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Home"));

    await user.keyboard("{ArrowDown}{ArrowDown}{Enter}");

    await expectAt("/admin/series");
  });
});

describe("CommandPalette actions", () => {
  it.each([
    ["add movie", "Add movie…", "movie"],
    ["add series", "Add series…", "series"],
    ["album", "Add artist or album…", "artist"],
  ])("opens the Add dialog empty from “%s”", async (typed, name, kind) => {
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), typed);
    // The rows are drawn anew once the answers to what was typed are in.
    await screen.findByRole("option", { name: new RegExp(`Search TMDB for “${typed}”`) });
    await user.click(screen.getByRole("option", { name }));

    expect(useUiStore.getState().addTitleModal).toEqual({ step: "search", kind, query: "" });
  });

  it("has no Search releases", async () => {
    const user = userEvent.setup();
    renderOpenPalette();
    expect(screen.queryByRole("option", { name: /Search releases/ })).toBeNull();

    await user.type(field(), "search releases");
    await screen.findByRole("option", { name: /Search TMDB for/ });

    expect(screen.queryByRole("option", { name: /Search releases/ })).toBeNull();
  });
});

describe("CommandPalette, what Enter does", () => {
  it("opens the library's title", async () => {
    const lookups = stubTmdb([]);
    stubLibrary({ tulsa: [movieHit({ id: 42, title: "Tulsa King" }, { match: "starts" })] });
    const user = userEvent.setup();
    const { onClose } = renderOpenPalette();

    await user.type(field(), "tulsa");
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Tulsa King"));
    expect(screen.getAllByRole("option")[0]).toBe(selectedRow());
    await user.keyboard("{Enter}");

    expect(onClose).toHaveBeenCalled();
    await expectAt("/admin/movies/42");
    expect(lookups).toEqual([]);
  });

  it("opens a page named exactly so before an album that only holds the word", async () => {
    stubLibrary({
      movies: [albumHit({ id: 7, title: "Music for Movies" }, { match: "words" })],
    });
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "movies");
    await waitFor(() => expect(selectedRow()).toHaveTextContent(/^Movies$/));
    expect(groupNames()[0]).toBe("Actions");
    expect(screen.getAllByRole("option")[0]).toBe(selectedRow());
    await user.keyboard("{Enter}");

    await expectAt("/admin/movies");
  });

  it("opens a held album named like a page", async () => {
    stubLibrary({ home: [albumHit({ id: 9, title: "Home", artist_name: "Caribou" })] });
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "home");
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Caribou"));
    await user.keyboard("{Enter}");

    await expectAt("/admin/albums/9");
  });

  it("waits for the library's answer when it comes first", async () => {
    server.use(
      http.get("/api/library/search", async () => {
        await delay(60);
        return HttpResponse.json([movieHit({ id: 42, title: "Home" })]);
      }),
    );
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "home{Enter}");

    expect(screen.getByTestId("location")).toHaveTextContent("/admin/movies");
    await expectAt("/admin/movies/42");
  });

  it("asks TMDB when the library turns out to have nothing, and adds nothing", async () => {
    const lookups = stubTmdb([movieCandidate({ title: "Gladiator", tmdb_id: 98 })]);
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "gladiator{Enter}");

    const row = await screen.findByRole("option", { name: /Gladiator.*Add/ });
    await waitFor(() => expect(row).toHaveAttribute("aria-selected", "true"));
    expect(lookups.sort()).toEqual(["movies", "series"]);
    expect(useUiStore.getState().addTitleModal).toBeNull();
  });

  it("drops the wait when the words change", async () => {
    stubLibrary({
      home: [movieHit({ id: 1, title: "Home" })],
      homeland: [movieHit({ id: 2, title: "Homeland" })],
    });
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "home{Enter}land");

    await waitFor(() => expect(selectedRow()).toHaveTextContent("Homeland"));
    expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\/movies$/);
  });

  it("drops the wait when the library cannot be searched", async () => {
    const lookups = stubTmdb([]);
    server.use(http.get("/api/library/search", () => apiError(500, "internal", "broken")));
    const user = userEvent.setup();
    renderOpenPalette();

    await user.type(field(), "gladiator{Enter}");

    expect(await screen.findByText("Couldn't search your library.")).toBeInTheDocument();
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Search TMDB for “gladiator”"));
    expect(lookups).toEqual([]);
  });

  it("does nothing while TMDB is asked, and nothing for a key held down", async () => {
    let answer: (() => void) | undefined;
    const asked = new Promise<void>((resolve) => {
      answer = resolve;
    });
    stubLists();
    stubTmdb([]);
    const sent: unknown[] = [];
    server.use(
      http.get("/api/movies/lookup", async () => {
        await asked;
        return HttpResponse.json([movieCandidate({ title: "Gladiator", tmdb_id: 98 })]);
      }),
      http.post("/api/movies", async ({ request }) => {
        sent.push(await request.json());
        return HttpResponse.json({ id: 1, title: "Gladiator", release_gate: null });
      }),
    );
    const user = userEvent.setup();
    const { onClose } = renderOpenPalette();
    await user.type(field(), "gladiator");
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Search TMDB"));

    await user.keyboard("{Enter}");
    await screen.findByRole("group", { name: /^TMDB/ });
    expect(selectedRow()).toBeNull();
    await user.keyboard("{Enter}");
    answer?.();
    await waitFor(() => expect(selectedRow()).toHaveTextContent("Gladiator"));
    fireEvent.keyDown(field(), { key: "Enter", repeat: true });

    await user.type(field(), "s");
    await screen.findByRole("option", { name: /Search TMDB for “gladiators”/ });
    expect(sent).toEqual([]);
    expect(onClose).not.toHaveBeenCalled();
  });

  it("presses the button that holds the focus, not the selected row", async () => {
    let asks = 0;
    server.use(
      http.get("/api/library/search", () => {
        asks += 1;
        return asks === 1
          ? apiError(500, "internal", "broken")
          : HttpResponse.json([movieHit({ id: 1, title: "Dune" })]);
      }),
    );
    const lookups = stubTmdb([]);
    const user = userEvent.setup();
    renderOpenPalette();
    await user.type(field(), "dune");
    (await screen.findByRole("button", { name: "Retry" })).focus();

    await user.keyboard("{Enter}");

    expect(await screen.findByRole("option", { name: /^Dune/ })).toBeInTheDocument();
    expect(lookups).toEqual([]);
  });
});

describe("CommandPalette while it closes", () => {
  it.each(["phone", "desktop"])("keeps its field and its rows on the %s", async (width) => {
    if (width === "desktop") {
      stubDesktop();
    }
    holdClosing();
    stubLibrary({ tulsa: [movieHit({ id: 42, title: "Tulsa King" })] });
    const user = userEvent.setup();
    renderOpenPalette();
    const palette = screen.getByRole("dialog", { name: "Command palette" });
    await user.type(field(), "tulsa");
    const row = await screen.findByRole("option", { name: /^Tulsa King/ });

    await user.keyboard("{Escape}");

    expect(palette).toHaveAttribute("data-state", "closed");
    expect(within(palette).getByPlaceholderText(/Search library/)).toHaveValue("tulsa");
    expect(palette).toContainElement(row);
    expect(row.closest("[inert]")).not.toBeNull();
  });

  it("runs no Enter that still waited for the library", async () => {
    let answer: (() => void) | undefined;
    const asked = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      http.get("/api/library/search", async () => {
        await asked;
        return HttpResponse.json([movieHit({ id: 42, title: "Home" })]);
      }),
    );
    holdClosing();
    const user = userEvent.setup();
    renderOpenPalette();
    const palette = screen.getByRole("dialog", { name: "Command palette" });
    await user.type(field(), "home{Enter}{Escape}");
    expect(palette).toHaveAttribute("data-state", "closed");

    answer?.();

    expect(await within(palette).findByText("Movie · 2024")).toBeInTheDocument();
    expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\/movies$/);
  });

  it("starts anew when it is opened again before it is gone", async () => {
    holdClosing();
    const user = userEvent.setup();
    renderOpenPalette();
    await user.type(field(), "tulsa{Escape}");

    act(() => useUiStore.getState().setCommandPaletteOpen(true));

    expect(field()).toHaveValue("");
    expect(field()).toHaveFocus();
    expect(field().closest("[inert]")).toBeNull();
  });
});
