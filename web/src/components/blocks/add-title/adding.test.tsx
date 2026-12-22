import type { QueryClient } from "@tanstack/react-query";
import { afterEach, describe, expect, it } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { delay, http, HttpResponse } from "msw";

import type { AlbumCandidateView } from "@/lib/api";
import {
  ALBUMS_ONLY,
  DUNE,
  MOVIES_FOLDER,
  MUSIC_FOLDER,
  OK_COMPUTER,
  openAddDialog,
  RADIOHEAD,
  SEVERANCE,
  stubLists,
  stubMusicLookups,
  TV_FOLDER,
} from "@/test/add-title";
import { classesOf, expectText, surfaceOf } from "@/test/contrast";
import {
  apiError,
  HD_ENGLISH,
  makeAlbum,
  makeArtist,
  makeArtistDetail,
  makeMovie,
  QUALITY_PROFILE,
} from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { testQueryClient } from "@/test/render";
import { server } from "@/test/server";
import { useUiStore } from "@/store";
import type { AddPick, AddTitleKind } from "@/store/add-title";

const SECOND_FOLDER = { ...MOVIES_FOLDER, id: 8, path: "/mnt/more/movies" };
const SECOND_PROFILE = { ...QUALITY_PROFILE, id: 9, name: "4K" };
const NEW_RADIOHEAD = makeArtistDetail({
  artist: makeArtist({ id: 9, mb_id: RADIOHEAD.mb_id }),
  albums: [
    makeAlbum({ id: 30, artist_id: 9, title: "Kid A", monitored: false }),
    makeAlbum({ id: 31, artist_id: 9, title: "OK Computer" }),
  ],
});

function openSearch(kind: AddTitleKind, query: string) {
  return openAddDialog({ step: "search", kind, query });
}

function openPick(pick: AddPick, queryClient: QueryClient = testQueryClient()) {
  return openAddDialog({ step: "add", pick }, queryClient);
}

function stubPost(route: string, answer: () => Response | Promise<Response>) {
  const sent: unknown[] = [];
  server.use(
    http.post(route, async ({ request }) => {
      sent.push(await request.json());
      return answer();
    }),
  );
  return sent;
}

const added = (body: object) => () => HttpResponse.json(body, { status: 201 });

function stubDune() {
  server.use(http.get("/api/movies/lookup", () => HttpResponse.json([DUNE])));
}

function held(answer: () => Response) {
  let release: () => void = () => {};
  const released = new Promise<void>((resolve) => {
    release = resolve;
  });
  return {
    answer: async () => {
      await released;
      return answer();
    },
    release: () => release(),
  };
}

async function row(name: RegExp) {
  return screen.findByRole("button", { name });
}

function at() {
  return screen.getByTestId("location");
}

afterEach(() => useUiStore.getState().closeAddModal());

describe("a row that adds", () => {
  it("adds a movie at once and opens its page, the focus on its title", async () => {
    stubLists();
    stubDune();
    const sent = stubPost(
      "/api/movies",
      added({ id: 42, title: "Dune: Part Two", release_gate: null }),
    );
    const user = userEvent.setup();
    openSearch("movie", "dune");

    await user.click(await row(/Dune: Part Two/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/movies/42"));
    expect(await screen.findByText("Added “Dune: Part Two”, searching now")).toBeInTheDocument();
    expect(sent).toEqual([
      { tmdb_id: 693_134, root_folder_id: 1, quality_profile_id: 1, monitored: true },
    ]);
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(screen.getByRole("heading", { name: "Page" })).toHaveFocus());
  });

  it("says the day a movie not out yet starts being searched", async () => {
    stubLists();
    stubDune();
    stubPost(
      "/api/movies",
      added({
        id: 42,
        title: "Dune: Part Two",
        release_gate: { release: "cinema", opens_at: "2099-12-03T12:00:00+00:00" },
      }),
    );
    const user = userEvent.setup();
    openSearch("movie", "dune");

    await user.click(await row(/Dune: Part Two/));

    expect(
      await screen.findByText(/^Added “Dune: Part Two”, searching from 3 Dec/),
    ).toBeInTheDocument();
  });

  it("adds an album of an artist the library holds to that artist", async () => {
    // No list is stubbed: the artist's own folder and profile apply.
    stubMusicLookups([], [{ ...OK_COMPUTER, artist_id: 77 }]);
    const sent = stubPost(
      "/api/artists/77/albums",
      added(makeAlbum({ id: 31, artist_id: 77, title: "OK Computer" })),
    );
    const user = userEvent.setup();
    openSearch("artist", "ok computer");

    await user.click(await row(/OK Computer/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/albums/31"));
    expect(sent).toEqual([{ release_group_mb_id: OK_COMPUTER.mb_id }]);
    expect(await screen.findAllByText("Added “OK Computer”, searching now")).toHaveLength(1);
  });

  it("adds an album of a new artist with the artist, on the default album types", async () => {
    stubLists();
    stubMusicLookups([], [OK_COMPUTER]);
    const sent = stubPost("/api/artists", added(NEW_RADIOHEAD.artist));
    server.use(http.get("/api/artists/9", () => HttpResponse.json(NEW_RADIOHEAD)));
    const user = userEvent.setup();
    openSearch("artist", "ok computer");

    await user.click(await row(/OK Computer/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/albums/31"));
    expect(sent).toEqual([
      {
        mb_id: RADIOHEAD.mb_id,
        root_folder_id: 3,
        quality_profile_id: 3,
        metadata_profile_id: 4,
        monitored: true,
        release_group_mb_id: OK_COMPUTER.mb_id,
      },
    ]);
  });

  it("opens the artist when the new album cannot be read back", async () => {
    stubLists();
    stubMusicLookups([], [OK_COMPUTER]);
    stubPost("/api/artists", added(NEW_RADIOHEAD.artist));
    server.use(http.get("/api/artists/9", () => apiError(500, "internal", "unreadable")));
    const user = userEvent.setup();
    openSearch("artist", "ok computer");

    await user.click(await row(/OK Computer/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/artists/9"));
    expect(await screen.findByText("Added “OK Computer”")).toBeInTheDocument();
  });

  it("shows a refusal under its row, and a new tap tries again", async () => {
    stubLists();
    stubDune();
    let answers = 0;
    const sent = stubPost("/api/movies", () => {
      answers += 1;
      return answers === 1
        ? apiError(502, "upstream", "TMDB did not answer.")
        : added({ id: 42, title: "Dune: Part Two", release_gate: null })();
    });
    const user = userEvent.setup();
    openSearch("movie", "dune");
    await user.click(await row(/Dune: Part Two/));

    expect(await screen.findByRole("alert")).toHaveTextContent("TMDB did not answer.");
    expect(at()).toHaveTextContent(/^\/admin\/movies$/);
    await user.click(await row(/Dune: Part Two.*Add$/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/movies/42"));
    expect(sent).toHaveLength(2);
  });

  it("says why when its folders cannot be read", async () => {
    stubLists();
    stubDune();
    server.use(
      http.get("/api/root-folders", () => apiError(500, "internal", "The library is locked.")),
    );
    const user = userEvent.setup();
    openSearch("movie", "dune");

    await user.click(await row(/Dune: Part Two/));

    expect(await screen.findByRole("alert")).toHaveTextContent("The library is locked.");
  });
});

describe("one tap, one add", () => {
  it("sends one request for a double tap, a second press and a key held down", async () => {
    stubLists();
    stubDune();
    const slow = held(added({ id: 42, title: "Dune: Part Two", release_gate: null }));
    const sent = stubPost("/api/movies", slow.answer);
    const user = userEvent.setup();
    openSearch("movie", "dune");
    const dune = await row(/Dune: Part Two/);

    await user.dblClick(dune);
    await waitFor(() => expect(dune).toHaveTextContent("Adding…"));
    expect(dune).toHaveAttribute("aria-disabled", "true");
    dune.focus();
    await user.keyboard("{Enter}{Enter}");
    slow.release();

    await waitFor(() => expect(at()).toHaveTextContent("/admin/movies/42"));
    expect(sent).toHaveLength(1);
  });

  it("does not add again when the dialog is closed and opened while it runs", async () => {
    stubLists();
    stubDune();
    const slow = held(added({ id: 42, title: "Dune: Part Two", release_gate: null }));
    const sent = stubPost("/api/movies", slow.answer);
    const user = userEvent.setup();
    openSearch("movie", "dune");
    await user.click(await row(/Dune: Part Two/));
    await waitFor(() => expect(sent).toHaveLength(1));

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    act(() => useUiStore.getState().openAddModal("movie", "dune"));
    const again = await row(/Dune: Part Two.*Adding…/);
    await user.click(again);
    act(() => useUiStore.getState().openAddPick({ kind: "movie", candidate: DUNE }));
    expect(await screen.findByRole("button", { name: "Adding…" })).toBeDisabled();
    slow.release();

    expect(await screen.findByText("Added “Dune: Part Two”, searching now")).toBeInTheDocument();
    expect(sent).toHaveLength(1);
    // The one who started it is gone, so nothing is opened over what is on screen now.
    expect(at()).toHaveTextContent(/^\/admin\/movies$/);
  });

  it("offers a title just added to nobody, before its lookup is read anew", async () => {
    stubLists();
    let lookups = 0;
    server.use(
      http.get("/api/movies/lookup", async () => {
        lookups += 1;
        if (lookups > 1) {
          await delay("infinite");
        }
        return HttpResponse.json([DUNE]);
      }),
    );
    const sent = stubPost(
      "/api/movies",
      added({ id: 42, title: "Dune: Part Two", release_gate: null }),
    );
    const user = userEvent.setup();
    openSearch("movie", "dune");
    await user.click(await row(/Dune: Part Two/));
    await waitFor(() => expect(at()).toHaveTextContent("/admin/movies/42"));

    act(() => useUiStore.getState().openAddModal("movie", "dune"));
    await user.click(await row(/Dune: Part Two.*Already added/));

    expect(at()).toHaveTextContent("/admin/movies/42");
    expect(sent).toHaveLength(1);
  });

  it("adds a second album of an artist just added to that artist", async () => {
    stubLists();
    const amnesiac = { ...OK_COMPUTER, mb_id: "amnesiac", title: "Amnesiac" };
    let lookups = 0;
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([])),
      http.get("/api/albums/lookup", async () => {
        lookups += 1;
        if (lookups > 1) {
          await delay("infinite");
        }
        return HttpResponse.json([OK_COMPUTER, amnesiac]);
      }),
      http.get("/api/artists/9", () => HttpResponse.json(NEW_RADIOHEAD)),
    );
    const artists = stubPost("/api/artists", added(NEW_RADIOHEAD.artist));
    const albums = stubPost(
      "/api/artists/9/albums",
      added(makeAlbum({ id: 33, artist_id: 9, title: "Amnesiac" })),
    );
    const user = userEvent.setup();
    openSearch("artist", "radiohead");
    await user.click(await row(/OK Computer/));
    await waitFor(() => expect(at()).toHaveTextContent("/admin/albums/31"));

    act(() => useUiStore.getState().openAddModal("artist", "radiohead"));
    expect(await row(/OK Computer.*Already added/)).toBeVisible();
    await user.click(await row(/Amnesiac.*Add$/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/albums/33"));
    expect(artists).toHaveLength(1);
    expect(albums).toEqual([{ release_group_mb_id: "amnesiac" }]);
  });

  it("says a refusal in a notice once the dialog is closed", async () => {
    stubLists();
    stubDune();
    const slow = held(() => apiError(502, "upstream", "TMDB did not answer."));
    const sent = stubPost("/api/movies", slow.answer);
    const user = userEvent.setup();
    openSearch("movie", "dune");
    await user.click(await row(/Dune: Part Two/));
    await waitFor(() => expect(sent).toHaveLength(1));

    await user.keyboard("{Escape}");
    slow.release();

    expect(await screen.findByText("TMDB did not answer.")).toBeInTheDocument();
  });

  it("adds nothing for the Enter that opened the questions, still held down", async () => {
    // No add is stubbed: one would fail the test.
    stubLists();
    server.use(http.get("/api/series/lookup", () => HttpResponse.json([SEVERANCE])));
    const user = userEvent.setup();
    openSearch("series", "severance");
    (await row(/Severance/)).focus();
    await user.keyboard("{Enter}");

    const add = await screen.findByRole("button", { name: "Add series" });
    await waitFor(() => expect(add).toHaveFocus());
    expect(fireEvent.keyDown(add, { key: "Enter", repeat: true })).toBe(false);
    expect(fireEvent.keyDown(add, { key: "Enter" })).toBe(true);
  });
});

describe("what an add asks", () => {
  it("asks for the folder when there are two, and adds with the one chosen", async () => {
    stubLists({ folders: [MOVIES_FOLDER, SECOND_FOLDER] });
    stubDune();
    const sent = stubPost("/api/movies", added({ id: 42, title: "Dune", release_gate: null }));
    const user = userEvent.setup();
    openSearch("movie", "dune");
    await user.click(await row(/Dune: Part Two/));

    const dialog = await screen.findByRole("dialog", { name: "Dune: Part Two" });
    expect(within(dialog).queryByRole("combobox", { name: "Quality profile" })).toBeNull();
    await user.click(within(dialog).getByRole("combobox", { name: "Root folder" }));
    await user.click(await screen.findByRole("option", { name: "/mnt/more/movies" }));
    await user.click(within(dialog).getByRole("button", { name: "Add movie" }));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/movies/42"));
    expect(sent).toEqual([
      { tmdb_id: 693_134, root_folder_id: 8, quality_profile_id: 1, monitored: true },
    ]);
  });

  it("asks for the profile when there are two, as R2-06 draws it", async () => {
    stubDesktop();
    stubLists({ profiles: [HD_ENGLISH, SECOND_PROFILE] });
    openPick({ kind: "movie", candidate: DUNE });

    const dialog = await screen.findByRole("dialog", { name: "Dune: Part Two" });
    expect(
      await within(dialog).findByRole("combobox", { name: "Quality profile" }),
    ).toHaveTextContent("HD English");
    expect(within(dialog).getByText("Movie · 2024 · TMDB")).toBeInTheDocument();
    expect(within(dialog).getByText("Wants WEB-DL 1080p in English")).toBeInTheDocument();
    expect(within(dialog).queryByRole("combobox", { name: "Root folder" })).toBeNull();
    expect(within(dialog).queryByRole("button", { name: /Back to results/ })).toBeNull();
    expect(within(dialog).getByRole("button", { name: "Cancel" })).toBeInTheDocument();
    expect(dialog).toHaveClass("sm:max-w-130");
    expect(dialog.querySelector("img")).toHaveAttribute(
      "src",
      `/api/artwork?url=${encodeURIComponent("https://img.example/dune2.jpg")}`,
    );
  });

  it.each([
    ["Latest season", { season_monitor: "LatestOnly", monitored: true }, ", searching now"],
    ["All seasons", { season_monitor: "All", monitored: true }, ", searching now"],
    ["None yet", { season_monitor: "None", monitored: false }, ""],
  ])("asks a series only for its seasons: %s", async (choice, seasons, notice) => {
    stubLists();
    server.use(http.get("/api/series/lookup", () => HttpResponse.json([SEVERANCE])));
    const sent = stubPost(
      "/api/series",
      added({ id: 7, title: "Severance", monitored: seasons.monitored }),
    );
    const user = userEvent.setup();
    openSearch("series", "severance");
    await user.click(await row(/Severance/));

    const dialog = await screen.findByRole("dialog", { name: "Severance" });
    const which = await within(dialog).findByRole("radiogroup", { name: "Which seasons?" });
    expect(within(which).getByRole("radio", { name: "Latest season" })).toBeChecked();
    expect(within(dialog).queryByRole("combobox")).toBeNull();
    expect(within(dialog).queryByRole("switch")).toBeNull();
    await user.click(within(which).getByRole("radio", { name: choice }));
    await user.click(within(dialog).getByRole("button", { name: "Add series" }));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/series/7"));
    expect(await screen.findByText(`Added “Severance”${notice}`)).toBeInTheDocument();
    expect(sent).toEqual([
      { tmdb_id: 95_396, root_folder_id: 2, quality_profile_id: 2, ...seasons },
    ]);
  });

  it("asks an artist only for its album types, the default one chosen", async () => {
    stubLists();
    stubMusicLookups([RADIOHEAD], []);
    const sent = stubPost("/api/artists", added({ id: 9, name: "Radiohead", monitored: true }));
    const user = userEvent.setup();
    openSearch("artist", "radiohead");
    await user.click(await row(/Radiohead/));

    const dialog = await screen.findByRole("dialog", { name: "Radiohead" });
    const types = await within(dialog).findByRole("combobox", { name: "Album types" });
    expect(types).toHaveTextContent("Albums only");
    expect(within(dialog).getAllByRole("combobox")).toHaveLength(1);
    await user.click(within(dialog).getByRole("button", { name: "Add artist" }));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/artists/9"));
    expect(sent).toEqual([
      {
        mb_id: RADIOHEAD.mb_id,
        root_folder_id: 3,
        quality_profile_id: 3,
        metadata_profile_id: 4,
        monitored: true,
      },
    ]);
  });

  it("starts on the Add button, so Enter adds, and goes back to the results", async () => {
    stubLists();
    server.use(http.get("/api/series/lookup", () => HttpResponse.json([SEVERANCE])));
    const user = userEvent.setup();
    openSearch("series", "severance");
    await user.click(await row(/Severance/));
    await waitFor(() => expect(screen.getByRole("button", { name: "Add series" })).toHaveFocus());

    await user.click(screen.getByRole("button", { name: "Back to results" }));

    expect(screen.getByRole("searchbox")).toHaveValue("severance");
    expect(await row(/Severance/)).toBeVisible();
  });

  it("is a bottom sheet on the phone, Add full width and no Cancel", async () => {
    stubLists({ profiles: [QUALITY_PROFILE, SECOND_PROFILE] });
    openPick({ kind: "movie", candidate: DUNE });

    const dialog = await screen.findByRole("dialog", { name: "Dune: Part Two" });
    expect(dialog).toHaveClass("bottom-0", "rounded-t-2xl");
    expect(await within(dialog).findByRole("button", { name: "Add movie" })).toHaveClass(
      "h-11",
      "w-full",
    );
    expect(within(dialog).queryByRole("button", { name: "Cancel" })).toBeNull();
  });

  it("names the new artist an album brings while it has something to ask", async () => {
    stubLists({ folders: [MUSIC_FOLDER, { ...MUSIC_FOLDER, id: 11, path: "/mnt/more/music" }] });
    openPick({ kind: "artist", candidate: OK_COMPUTER });

    const dialog = await screen.findByRole("dialog", { name: "OK Computer" });
    expect(
      await within(dialog).findByText("This adds Radiohead too, and gets only this album."),
    ).toBeInTheDocument();
    expect(within(dialog).getAllByRole("combobox")).toHaveLength(1);
    expect(within(dialog).getByRole("button", { name: "Add album" })).toBeEnabled();
  });

  it("shows a refused add in the dialog and stays open", async () => {
    stubLists({ profiles: [QUALITY_PROFILE, SECOND_PROFILE] });
    stubPost("/api/movies", () => apiError(502, "upstream", "TMDB did not answer."));
    const user = userEvent.setup();
    openPick({ kind: "movie", candidate: DUNE });

    await user.click(await screen.findByRole("button", { name: "Add movie" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("TMDB did not answer.");
    expect(screen.getByRole("dialog", { name: "Dune: Part Two" })).toBeInTheDocument();
  });

  it("shows failed settings with Retry", async () => {
    stubLists({ profiles: [QUALITY_PROFILE, SECOND_PROFILE] });
    let reads = 0;
    server.use(
      http.get("/api/root-folders", () => {
        reads += 1;
        return reads === 1
          ? apiError(500, "internal", "The library is locked.")
          : HttpResponse.json([MOVIES_FOLDER]);
      }),
    );
    const user = userEvent.setup();
    openPick({ kind: "movie", candidate: DUNE });

    expect(await screen.findByText("The library is locked.")).toBeInTheDocument();
    expect(screen.getByRole("dialog")).toHaveAccessibleDescription("Movie · 2024 · TMDB");
    await user.click(screen.getByRole("button", { name: "Retry" }));

    expect(await screen.findByRole("button", { name: "Add movie" })).toBeEnabled();
  });
});

describe("what stands in an add's way", () => {
  it.each([
    [
      "no folder",
      { folders: [TV_FOLDER] },
      "No root folder is configured for movies, so this cannot be added yet.",
      "Add one in Settings → Library",
      "/admin/settings/library#root-folders",
    ],
    [
      "a folder that is gone",
      { folders: [{ ...MOVIES_FOLDER, state: "missing" as const }] },
      "cider can’t find /mnt/media/movies, so nothing can be added to it yet.",
      "Check it in Settings → Library",
      "/admin/settings/library#root-folders",
    ],
    [
      "a folder closed to cider",
      { folders: [{ ...MOVIES_FOLDER, state: "refused" as const }] },
      "cider has no access to /mnt/media/movies, so nothing can be added to it yet.",
      "Check it in Settings → Library",
      "/admin/settings/library#root-folders",
    ],
    [
      "no profile",
      { profiles: [] },
      "No quality profile is set up for movies, so this cannot be added yet.",
      "Add one in Settings → Quality",
      "/admin/settings/quality#quality-profiles",
    ],
  ])("the row asks and says it: %s", async (_case, lists, text, action, path) => {
    // No add is stubbed: one would fail the test.
    stubLists(lists);
    stubDune();
    const user = userEvent.setup();
    openSearch("movie", "dune");
    await user.click(await row(/Dune: Part Two/));

    const note = (await screen.findByText((_, node) =>
      Boolean(node?.matches("p") && node.textContent?.startsWith(text)),
    )) as HTMLElement;
    expectText("add notice", classesOf(note), surfaceOf(note));
    expect(screen.getByRole("button", { name: "Add movie" })).toBeDisabled();
    await user.click(screen.getByRole("link", { name: action }));

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(at()).toHaveTextContent(path);
  });

  it.each([
    [
      "a series without a TMDB id",
      { kind: "series", candidate: { ...SEVERANCE, tmdb_id: null } },
      /has no TMDB id/,
      "Add series",
    ],
    [
      "an album without an artist",
      { kind: "artist", candidate: { ...OK_COMPUTER, artist_mb_id: null, artist_name: null } },
      /carries no artist credit/,
      "Add album",
    ],
  ] as const)("cannot be added: %s", async (_case, pick, reason, add) => {
    stubLists();
    openPick(pick);

    const note = await screen.findByText(reason);
    expectText("obstacle", classesOf(note), surfaceOf(note));
    expect(screen.queryByText(/gets only this album/)).toBeNull();
    expect(screen.getByRole("button", { name: add })).toBeDisabled();
  });
});

describe("lists that change while the questions stand", () => {
  it.each([
    [
      "the folder that was missing",
      { folders: [], profiles: [QUALITY_PROFILE, SECOND_PROFILE] },
      { profiles: [QUALITY_PROFILE, SECOND_PROFILE] },
    ],
    ["the profile that was missing", { profiles: [] }, { profiles: [QUALITY_PROFILE] }],
    [
      "two folders where there was none",
      { folders: [] },
      { folders: [MOVIES_FOLDER, SECOND_FOLDER] },
    ],
  ])("adds with %s", async (_case, before, after) => {
    stubLists(before);
    const sent = stubPost("/api/movies", added({ id: 42, title: "Dune", release_gate: null }));
    const queryClient = testQueryClient();
    const user = userEvent.setup();
    openPick({ kind: "movie", candidate: DUNE }, queryClient);
    await screen.findByText(/^No (root folder is configured|quality profile is set up)/);

    stubLists(after);
    await act(() => queryClient.invalidateQueries());

    await waitFor(() => expect(screen.queryByText(/^No (root folder|quality profile)/)).toBeNull());
    await user.click(screen.getByRole("button", { name: "Add movie" }));
    await waitFor(() => expect(at()).toHaveTextContent("/admin/movies/42"));
    expect(sent).toEqual([
      { tmdb_id: 693_134, root_folder_id: 1, quality_profile_id: 1, monitored: true },
    ]);
  });
});

describe("a title added elsewhere meanwhile", () => {
  const refuse = () => apiError(409, "conflict", "already there: b1392450");

  it("opens its page", async () => {
    stubLists();
    stubDune();
    stubPost("/api/movies", refuse);
    server.use(
      http.get("/api/library/search", () =>
        HttpResponse.json([
          {
            match: "exact",
            held: false,
            title: { kind: "movie", ...makeMovie({ id: 6, tmdb_id: 1 }) },
          },
          {
            match: "exact",
            held: false,
            title: { kind: "movie", ...makeMovie({ id: 5, tmdb_id: DUNE.tmdb_id }) },
          },
        ]),
      ),
    );
    const user = userEvent.setup();
    openSearch("movie", "dune");

    await user.click(await row(/Dune: Part Two/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/movies/5"));
    expect(
      await screen.findByText("“Dune: Part Two” is already in the library, so it opens instead."),
    ).toBeInTheDocument();
  });

  function stubLookupsThen(later: Partial<AlbumCandidateView>) {
    let lookups = 0;
    server.use(
      http.get("/api/artists/lookup", () => HttpResponse.json([])),
      http.get("/api/albums/lookup", () => {
        lookups += 1;
        return HttpResponse.json([lookups === 1 ? OK_COMPUTER : { ...OK_COMPUTER, ...later }]);
      }),
    );
  }

  it("opens the album of the artist who has it, and names him", async () => {
    stubLists();
    stubLookupsThen({ artist_id: 12, library: { id: 88, held: false } });
    server.use(
      http.get("/api/artists/12", () =>
        HttpResponse.json(makeArtistDetail({ artist: makeArtist({ id: 12, name: "Thom Yorke" }) })),
      ),
    );
    stubPost("/api/artists", refuse);
    const user = userEvent.setup();
    openSearch("artist", "ok computer");

    await user.click(await row(/OK Computer/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/albums/88"));
    expect(
      await screen.findByText(
        "“OK Computer” is already in the library under Thom Yorke, so it opens instead.",
      ),
    ).toBeInTheDocument();
  });

  it("gets an album of an artist the library has since", async () => {
    stubLists();
    stubLookupsThen({ artist_id: 9 });
    stubPost("/api/artists", refuse);
    const sent = stubPost(
      "/api/artists/9/albums",
      added(makeAlbum({ id: 31, artist_id: 9, title: "OK Computer" })),
    );
    const user = userEvent.setup();
    openSearch("artist", "ok computer");

    await user.click(await row(/OK Computer/));

    await waitFor(() => expect(at()).toHaveTextContent("/admin/albums/31"));
    expect(sent).toEqual([{ release_group_mb_id: OK_COMPUTER.mb_id }]);
    expect(await screen.findByText("Added “OK Computer”, searching now")).toBeInTheDocument();
    expect(screen.queryByText(/already in the library/)).toBeNull();
  });

  it("says so in words when it cannot tell where", async () => {
    stubLists({ albumTypes: [ALBUMS_ONLY] });
    stubMusicLookups([], [OK_COMPUTER]);
    stubPost("/api/artists", refuse);
    const user = userEvent.setup();
    openSearch("artist", "ok computer");

    await user.click(await row(/OK Computer/));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      /^The library already has this album or its artist, so nothing was added\.$/,
    );
  });
});
