import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";

import type { RootFolderView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { EMPTY_ROOT_FOLDER, apiError } from "@/test/fixtures";
import { makeLibraryMockup, makeLibraryRoots } from "@/test/library";
import { stubDesktop } from "@/test/music";
import { Where } from "@/test/where";
import { useHome } from "@/hooks/useHome";
import { useScanStatus } from "@/hooks/useLibraryScan";
import { RootFolderPage, RootFoldersGroup } from "@/routes/admin/settings/groups/RootFoldersGroup";

const MOVIE_ROOT: RootFolderView = {
  ...EMPTY_ROOT_FOLDER,
  created_at: 1700000000,
  id: 1,
  media_type: "movies",
  path: "/mnt/media/movies",
};

// When the mockup's hard-link checks ran.
const NOW = new Date(2026, 10, 13, 18, 0);

function serveRoots(roots: RootFolderView[]) {
  server.use(http.get("/api/root-folders", () => HttpResponse.json(roots)));
}

// The folders the picker lists under each path; `""` holds the ones cider sees.
function serveFolders(folders: Readonly<Record<string, readonly string[]>> = { "": [] }) {
  server.use(
    http.get("/api/fs/browse", ({ request }) =>
      HttpResponse.json(
        (folders[new URL(request.url).searchParams.get("path") ?? ""] ?? []).map((path) => ({
          name: path.slice(path.lastIndexOf("/") + 1),
          path,
        })),
      ),
    ),
  );
}

function rowOf(path: string): HTMLElement {
  const row = screen.getByText(path).closest<HTMLElement>("[data-testid^=root-folder-row]");
  if (row === null) {
    throw new Error(`no row holds ${path}`);
  }
  return row;
}

describe("RootFoldersGroup from lg", () => {
  beforeEach(() => {
    stubDesktop();
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it("draws each root with its chip and holdings; only a copying root names its clients", async () => {
    serveRoots(makeLibraryRoots());
    renderWithProviders(<RootFoldersGroup />);

    await screen.findByText("/music");
    const movies = rowOf("/library/movies");
    expect(within(movies).getAllByText("Hardlinks")).toHaveLength(1);
    expect(
      within(movies).getByText("Movies · 23 movies · 76.0 GB · 11.3 TB free"),
    ).toBeInTheDocument();
    expect(within(movies).queryByText("qBittorrent")).not.toBeInTheDocument();
    const music = rowOf("/music");
    expect(
      within(music).getByText("Music · 409 artists · 543 GB · 11.3 TB free"),
    ).toBeInTheDocument();
    expect(within(music).getAllByText("Imports copy")).toHaveLength(1);
    expect(
      within(music).getByText(
        "qBittorrent and slskd download to another filesystem, so each import here is a full copy.",
      ),
    ).toBeInTheDocument();
    expect(within(movies).queryByRole("button", { name: "Accept copies" })).not.toBeInTheDocument();
  });

  it("titles the group with its count, says when the checks ran and offers Add root folder", async () => {
    serveRoots(makeLibraryRoots());
    renderWithProviders(<RootFoldersGroup />);

    const group = await screen.findByRole("region", { name: /Root folders/ });
    expect(
      await within(group).findByRole("heading", { name: "Root folders 3" }),
    ).toBeInTheDocument();
    expect(within(group).getByText("Checked 9 Nov")).toBeInTheDocument();
    expect(within(group).getByRole("button", { name: "Add root folder" })).toBeInTheDocument();
  });

  it("chips a root a pair was not tested for, leaving each client's line to its page", async () => {
    const [, , music] = makeLibraryRoots();
    if (music === undefined) throw new Error("no music root");
    serveRoots([
      {
        ...music,
        copies_accepted_at: Math.floor(new Date(2026, 10, 11, 9, 0).getTime() / 1000),
        hardlink: [
          {
            client: "qBittorrent",
            state: "copies_accepted",
            downloads: "/library/downloads",
            reason: null,
          },
          { client: "slskd", state: "untested", downloads: null, reason: "permission denied" },
        ],
      },
    ]);
    renderWithProviders(<RootFoldersGroup />);

    await screen.findByText("/music");
    const row = rowOf("/music");
    expect(within(row).getAllByText("Not tested")).toHaveLength(1);
    expect(within(row).queryByText("permission denied")).not.toBeInTheDocument();
    expect(within(row).queryByRole("button", { name: "Accept copies" })).not.toBeInTheDocument();
  });

  it.each([
    ["missing", "Not found"],
    ["refused", "No access"],
  ] as const)("says a %s root is %s, with nothing about copies", async (state, word) => {
    const [, , music] = makeLibraryRoots();
    if (music === undefined) throw new Error("no music root");
    serveRoots([{ ...music, state, free_bytes: null }]);
    renderWithProviders(<RootFoldersGroup />);

    await screen.findByText("/music");
    const row = rowOf("/music");
    expect(within(row).getByText(word)).toBeInTheDocument();
    expect(within(row).getByText("Music · 409 artists · 543 GB")).toBeInTheDocument();
    expect(within(row).queryByText("Imports copy")).toBeNull();
    expect(within(row).queryByText(/full copy/)).toBeNull();
    expect(within(row).queryByRole("button", { name: "Accept copies" })).toBeNull();
  });

  it("accepts copies for a root that copies", async () => {
    const user = userEvent.setup();
    let roots = makeLibraryRoots();
    let accepted: string | null = null;
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json(roots)),
      http.post("/api/root-folders/:id/accept-copies", ({ params }) => {
        accepted = String(params.id);
        roots = roots.map((root) =>
          String(root.id) === accepted
            ? {
                ...root,
                copies_accepted_at: Math.floor(NOW.getTime() / 1000),
                hardlink: root.hardlink.map((check) => ({
                  ...check,
                  state: "copies_accepted" as const,
                })),
              }
            : root,
        );
        return HttpResponse.json(roots[2]);
      }),
    );
    renderWithProviders(
      <>
        <RootFoldersGroup />
        <Toaster />
      </>,
    );

    await user.click(await screen.findByRole("button", { name: "Accept copies" }));

    await waitFor(() =>
      expect(within(rowOf("/music")).getByText("Copies, accepted 13 Nov")).toBeInTheDocument(),
    );
    expect(accepted).toBe("3");
    expect(await screen.findByText("Copies accepted for /music")).toBeInTheDocument();
  });

  it("shows a refused Accept copies on its root, not as a toast", async () => {
    const user = userEvent.setup();
    serveRoots(makeLibraryRoots());
    server.use(
      http.post("/api/root-folders/3/accept-copies", () =>
        apiError(404, "not_found", "root folder not found"),
      ),
    );
    renderWithProviders(<RootFoldersGroup />);

    await user.click(await screen.findByRole("button", { name: "Accept copies" }));

    expect(await within(rowOf("/music")).findByRole("alert")).toHaveTextContent(
      "root folder not found",
    );
  });

  it("refuses to delete a root titles use, naming how many, in its menu", async () => {
    const user = userEvent.setup();
    serveRoots(makeLibraryRoots());
    renderWithProviders(<RootFoldersGroup />);

    await user.click(await screen.findByRole("button", { name: "Actions for /library/tv" }));

    const item = await screen.findByRole("menuitem", { name: /Delete root folder/ });
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(
      "43 series are stored here. Move them to another root folder or delete them first.",
    );
  });

  it("deletes a root nothing uses after a confirm, then returns focus to Add", async () => {
    const user = userEvent.setup();
    let folders = [MOVIE_ROOT];
    let deleted: string | null = null;
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json(folders)),
      http.delete("/api/root-folders/:id", ({ params }) => {
        deleted = String(params.id);
        folders = [];
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderWithProviders(<RootFoldersGroup />);

    await user.click(await screen.findByRole("button", { name: "Actions for /mnt/media/movies" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete root folder" }));
    const confirm = await screen.findByRole("dialog", { name: "Delete root folder?" });
    expect(within(confirm).getByText(/Files on disk are not removed/)).toBeInTheDocument();
    await user.click(within(confirm).getByRole("button", { name: "Delete" }));

    await waitFor(() => expect(screen.queryByText("/mnt/media/movies")).not.toBeInTheDocument());
    expect(deleted).toBe("1");
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Add root folder" })).toHaveFocus(),
    );
  });

  it.each([
    [
      "deleted",
      async (user: UserEvent) => {
        await user.click(
          await screen.findByRole("button", { name: "Actions for /mnt/media/movies" }),
        );
        await user.click(await screen.findByRole("menuitem", { name: "Delete root folder" }));
        await user.click(await screen.findByRole("button", { name: "Delete" }));
      },
    ],
    [
      "added",
      async (user: UserEvent) => {
        await user.click(await screen.findByRole("button", { name: "Add root folder" }));
        const dialog = await screen.findByRole("dialog", { name: "Add root folder" });
        await user.type(within(dialog).getByLabelText("Path"), "/srv/tv");
        await user.click(within(dialog).getByRole("button", { name: "Add" }));
      },
    ],
  ])("reads Home and the last scan again once a root is %s", async (_change, change) => {
    const user = userEvent.setup();
    const reads = { home: 0, scan: 0 };
    serveRoots([MOVIE_ROOT]);
    serveFolders();
    server.use(
      http.get("/api/home", () => {
        reads.home += 1;
        return HttpResponse.json(makeLibraryMockup(NOW).home);
      }),
      http.get("/api/library/scan", () => {
        reads.scan += 1;
        return HttpResponse.json(makeLibraryMockup(NOW).scan);
      }),
      http.delete("/api/root-folders/1", () => new HttpResponse(null, { status: 204 })),
      http.post("/api/root-folders", () => HttpResponse.json(MOVIE_ROOT)),
    );
    function Readers() {
      useHome();
      useScanStatus();
      return null;
    }
    renderWithProviders(
      <>
        <Readers />
        <RootFoldersGroup />
      </>,
    );
    await waitFor(() => expect(reads).toEqual({ home: 1, scan: 1 }));

    await change(user);

    await waitFor(() => expect(reads).toEqual({ home: 2, scan: 2 }));
  });

  it("keeps an in-use refusal that arrives anyway inside the delete confirm", async () => {
    const user = userEvent.setup();
    serveRoots([MOVIE_ROOT]);
    server.use(
      http.delete("/api/root-folders/1", () =>
        apiError(
          409,
          "conflict",
          "1 movie is stored in /mnt/media/movies. Move them to another root folder or delete them first.",
        ),
      ),
    );
    renderWithProviders(<RootFoldersGroup />);

    const trigger = await screen.findByRole("button", { name: "Actions for /mnt/media/movies" });
    await user.click(trigger);
    await user.click(await screen.findByRole("menuitem", { name: "Delete root folder" }));
    const confirm = await screen.findByRole("dialog", { name: "Delete root folder?" });
    await user.click(within(confirm).getByRole("button", { name: "Delete" }));

    expect(await within(confirm).findByRole("alert")).toHaveTextContent(
      "1 movie is stored in /mnt/media/movies.",
    );
    await user.click(within(confirm).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(trigger).toHaveFocus());
  });

  it("says so when there is no root folder yet", async () => {
    serveRoots([]);
    renderWithProviders(<RootFoldersGroup />);
    expect(await screen.findByText(/No root folders yet/)).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "Add root folder" })).toHaveLength(1);
  });

  it("surfaces a load error", async () => {
    server.use(http.get("/api/root-folders", () => apiError(500, "fs", "fs error")));
    renderWithProviders(<RootFoldersGroup />);
    expect(await screen.findByText("fs error")).toBeInTheDocument();
  });
});

describe("RootFoldersGroup below lg", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("lists each root as a row pushing its page, with its chip", async () => {
    serveRoots(makeLibraryRoots());
    renderWithProviders(<RootFoldersGroup />);

    const link = await screen.findByRole("link", { name: /\/music/ });
    expect(link).toHaveAttribute("href", "/admin/settings/library/root-folders/3");
    expect(link).toHaveTextContent("Imports copy · 409 artists");
    expect(screen.getAllByText("Hardlinks")).toHaveLength(2);
    expect(screen.getByText("Imports copy")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Actions for/ })).not.toBeInTheDocument();
  });

  it("opens Add root folder from its link row", async () => {
    const user = userEvent.setup();
    serveRoots(makeLibraryRoots());
    serveFolders();
    renderWithProviders(<RootFoldersGroup />);

    await user.click(await screen.findByRole("button", { name: "Add root folder" }));

    expect(await screen.findByRole("dialog", { name: "Add root folder" })).toBeInTheDocument();
  });
});

function renderRootPage(id: number) {
  return renderWithProviders(
    <Routes>
      <Route path="/admin/settings/library/root-folders/:id" element={<RootFolderPage />} />
      <Route path="/admin/settings/library" element={<Where />} />
    </Routes>,
    [`/admin/settings/library/root-folders/${id}`],
  );
}

describe("RootFolderPage", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"], now: NOW });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows what a root holds, how imports land, Accept copies and the refused delete", async () => {
    serveRoots(makeLibraryRoots());
    renderRootPage(3);

    expect(await screen.findByRole("heading", { level: 1, name: "/music" })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Library" })).toHaveAttribute(
      "href",
      "/admin/settings/library",
    );
    expect(screen.getByText("409 artists · 543 GB")).toBeInTheDocument();
    expect(screen.getByText("11.3 TB")).toBeInTheDocument();
    expect(screen.getByText("Checked 9 Nov, 22:03")).toBeInTheDocument();
    expect(screen.getAllByText("Copies")).toHaveLength(2);
    expect(
      screen.getByText("different filesystem than qBittorrent's downloads (/library/downloads)"),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Accept copies" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Delete root folder" })).toBeDisabled();
    expect(
      screen.getByText(
        "409 artists are stored here. Move them to another root folder or delete them first.",
      ),
    ).toBeInTheDocument();
  });

  it("leads with a root that is gone, leaving out its free space and how imports land", async () => {
    const [, , music] = makeLibraryRoots();
    if (music === undefined) throw new Error("no music root");
    serveRoots([{ ...music, state: "missing", free_bytes: null }]);
    renderRootPage(3);

    expect((await screen.findByText("Folder")).parentElement).toHaveTextContent("FolderNot found");
    expect(screen.getByText("409 artists · 543 GB")).toBeInTheDocument();
    expect(screen.queryByText("Free space")).toBeNull();
    expect(screen.queryByRole("heading", { name: "How imports land" })).toBeNull();
  });

  it("says nothing of how imports land before a check covers the root", async () => {
    serveRoots([{ ...MOVIE_ROOT, free_bytes: 1_000_000_000, hardlink_checked_at: 1_762_800_000 }]);
    renderRootPage(1);

    expect(await screen.findByText("Free space")).toBeInTheDocument();
    expect(screen.queryByText("Folder")).toBeNull();
    expect(screen.queryByText(/Checked/)).toBeNull();
    expect(screen.queryByRole("heading", { name: "How imports land" })).toBeNull();
  });

  it("deletes a root nothing uses after a confirm and goes back to Library", async () => {
    const user = userEvent.setup();
    serveRoots([MOVIE_ROOT]);
    server.use(http.delete("/api/root-folders/1", () => new HttpResponse(null, { status: 204 })));
    renderRootPage(1);

    await user.click(await screen.findByRole("button", { name: "Delete root folder" }));
    const confirm = await screen.findByRole("dialog", { name: "Delete root folder?" });
    await user.click(within(confirm).getByRole("button", { name: "Delete" }));

    expect(await screen.findByTestId("where")).toBeInTheDocument();
  });

  // The delete re-reads the root folders however it ends; the re-read answers more free
  // space, so the page showing it proves the delete's promise chain has settled.
  function serveRootThenReread() {
    let reads = 0;
    server.use(
      http.get("/api/root-folders", () => {
        reads += 1;
        return HttpResponse.json([
          reads === 1 ? MOVIE_ROOT : { ...MOVIE_ROOT, free_bytes: 2_000_000_000_000 },
        ]);
      }),
    );
  }

  // Either outcome ends the wait: the re-read shown on this page, or the Library page.
  async function deleteSettled() {
    await waitFor(() =>
      expect(screen.queryByText("2.0 TB") ?? screen.queryByTestId("where")).not.toBeNull(),
    );
  }

  it("stays on the root's page when the delete confirm is cancelled", async () => {
    const user = userEvent.setup();
    serveRootThenReread();
    renderRootPage(1);

    await user.click(await screen.findByRole("button", { name: "Delete root folder" }));
    const confirm = await screen.findByRole("dialog", { name: "Delete root folder?" });
    await user.click(within(confirm).getByRole("button", { name: "Cancel" }));

    await deleteSettled();
    expect(screen.queryByTestId("where")).toBeNull();
    expect(
      screen.getByRole("heading", { level: 1, name: "/mnt/media/movies" }),
    ).toBeInTheDocument();
  });

  it("stays on the root's page when a refused delete is closed", async () => {
    const user = userEvent.setup();
    serveRootThenReread();
    server.use(
      http.delete("/api/root-folders/1", () =>
        apiError(409, "conflict", "1 movie is stored here."),
      ),
    );
    renderRootPage(1);

    await user.click(await screen.findByRole("button", { name: "Delete root folder" }));
    const confirm = await screen.findByRole("dialog", { name: "Delete root folder?" });
    await user.click(within(confirm).getByRole("button", { name: "Delete" }));
    expect(await within(confirm).findByText("1 movie is stored here.")).toBeInTheDocument();
    await user.click(within(confirm).getByRole("button", { name: "Close" }));

    await deleteSettled();
    expect(screen.queryByTestId("where")).toBeNull();
    expect(
      screen.getByRole("heading", { level: 1, name: "/mnt/media/movies" }),
    ).toBeInTheDocument();
  });

  it("goes back to Library for a root that is gone", async () => {
    serveRoots(makeLibraryRoots());
    renderRootPage(99);

    expect(await screen.findByTestId("where")).toBeInTheDocument();
  });
});

describe("AddRootFolderDialog", () => {
  beforeEach(() => {
    serveFolders();
  });

  it("browses to a directory and creates a root folder from the chosen path", async () => {
    const user = userEvent.setup();
    serveRoots([]);
    serveFolders({ "": ["/mnt", "/media"], "/mnt": ["/mnt/movies"] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/root-folders", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...MOVIE_ROOT, path: (body as { path: string }).path });
      }),
    );

    renderWithProviders(<RootFoldersGroup />);
    await user.click(await screen.findByRole("button", { name: "Add root folder" }));
    const addDialog = await screen.findByRole("dialog");
    expect(addDialog).toHaveAccessibleDescription(
      "Choose what the folder holds and where it is on the server.",
    );
    await user.click(await within(addDialog).findByRole("button", { name: "Browse" }));
    expect(
      await screen.findByRole("dialog", { name: "Choose a folder" }),
    ).toHaveAccessibleDescription("Open a folder on the server, then use it.");

    await user.click(await screen.findByRole("button", { name: "mnt" }));
    await user.click(await screen.findByRole("button", { name: "Use this folder" }));

    const pathInput = within(addDialog).getByLabelText("Path");
    await waitFor(() => expect(pathInput).toHaveValue("/mnt"));

    await user.click(within(addDialog).getByRole("button", { name: "Add" }));
    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toEqual({ media_type: "movies", path: "/mnt" });
  });

  it("offers Movies, Series and Music, and adds a Series root as tv", async () => {
    const user = userEvent.setup();
    let body: unknown = null;
    server.use(
      http.get("/api/root-folders", () => HttpResponse.json([])),
      http.post("/api/root-folders", async ({ request }) => {
        body = await request.json();
        return HttpResponse.json({ ...MOVIE_ROOT, media_type: "tv", path: "/srv/tv" });
      }),
    );

    renderWithProviders(<RootFoldersGroup />);
    await user.click(await screen.findByRole("button", { name: "Add root folder" }));
    const addDialog = await screen.findByRole("dialog", { name: "Add root folder" });
    await user.click(within(addDialog).getByRole("combobox", { name: "Media type" }));
    const offered = (await screen.findAllByRole("option")).map((option) => option.textContent);
    await user.click(screen.getByRole("option", { name: "Series" }));
    await user.type(within(addDialog).getByLabelText("Path"), "/srv/tv");
    await user.click(within(addDialog).getByRole("button", { name: "Add" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect({ offered, body }).toEqual({
      offered: ["Movies", "Series", "Music"],
      body: { media_type: "tv", path: "/srv/tv" },
    });
  });

  it("rejects a relative path before submit", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/root-folders", () => HttpResponse.json([])));

    renderWithProviders(<RootFoldersGroup />);
    await user.click(await screen.findByRole("button", { name: "Add root folder" }));
    const addDialog = await screen.findByRole("dialog");
    await user.type(within(addDialog).getByLabelText("Path"), "not-an-absolute-path");

    expect(
      within(addDialog).getByText("Path must be absolute (start with /)."),
    ).toBeInTheDocument();
    expect(within(addDialog).getByRole("button", { name: "Add" })).toBeDisabled();
  });

  // Opens the dialog, types a path and presses Add; the server answers `refusal`.
  async function addRefused(refusal: () => Response) {
    const user = userEvent.setup();
    serveRoots([]);
    server.use(http.post("/api/root-folders", refusal));
    renderWithProviders(<RootFoldersGroup />);
    await user.click(await screen.findByRole("button", { name: "Add root folder" }));
    const dialog = await screen.findByRole("dialog", { name: "Add root folder" });
    await user.type(within(dialog).getByLabelText("Path"), "/mnt/media/movies");
    await user.click(within(dialog).getByRole("button", { name: "Add" }));
    return { user, dialog, alert: await within(dialog).findByRole("alert") };
  }

  const NOT_FOUND = () =>
    apiError(400, "bad_request", "cider can't find the folder /mnt/media/movies.");

  it("keeps a folder that is not there in the dialog, with at most six cider sees", async () => {
    const seen = ["a", "b", "c", "d", "e", "f", "g"].map((name) => `/${name}`);
    serveFolders({ "": seen, "/b": ["/b/movies"] });
    const { user, dialog, alert } = await addRefused(NOT_FOUND);

    expect(alert).toHaveTextContent("cider can't find the folder /mnt/media/movies.");
    const offered = (await within(dialog).findByText("cider sees")).parentElement;
    if (offered === null) {
      throw new Error("the folders follow their lead");
    }
    expect(
      within(offered)
        .getAllByRole("button")
        .map((button) => button.textContent),
    ).toEqual(seen.slice(0, 6));

    await user.click(within(offered).getByRole("button", { name: "/b" }));
    await user.click(await screen.findByRole("button", { name: "movies" }));
    await user.click(await screen.findByRole("button", { name: "Use this folder" }));

    await waitFor(() => expect(within(dialog).getByLabelText("Path")).toHaveValue("/b/movies"));
    expect(within(dialog).queryByRole("alert")).toBeNull();
  });

  it("clears the refusal once the path is typed on", async () => {
    const { user, dialog } = await addRefused(NOT_FOUND);

    await user.type(within(dialog).getByLabelText("Path"), "-4k");

    expect(within(dialog).queryByRole("alert")).toBeNull();
  });

  it("offers no other folder for one that is already added", async () => {
    serveFolders({ "": ["/media"] });
    const { dialog, alert } = await addRefused(() =>
      apiError(409, "conflict", "/mnt/media/movies is already added for Movies."),
    );

    expect(alert).toHaveTextContent("/mnt/media/movies is already added for Movies.");
    expect(within(dialog).getByRole("button", { name: "Browse" })).toBeInTheDocument();
    expect(within(dialog).queryByText("cider sees")).toBeNull();
  });

  it.each([
    ["lists nothing", () => serveFolders()],
    [
      "cannot be read",
      () => server.use(http.get("/api/fs/browse", () => apiError(403, "forbidden", "forbidden"))),
    ],
  ])("has no Browse and no word about it while the picker %s", async (_case, serve) => {
    serve();
    const { dialog } = await addRefused(NOT_FOUND);

    expect(within(dialog).queryByRole("button", { name: "Browse" })).toBeNull();
    expect(within(dialog).queryByText("cider sees")).toBeNull();
    expect(within(dialog).queryByText("forbidden")).toBeNull();
  });

  it("shows a path of the chosen library as its example", async () => {
    const user = userEvent.setup();
    serveRoots([]);
    renderWithProviders(<RootFoldersGroup />);
    await user.click(await screen.findByRole("button", { name: "Add root folder" }));
    const dialog = await screen.findByRole("dialog", { name: "Add root folder" });
    const path = within(dialog).getByLabelText("Path");
    expect(path).toHaveAttribute("placeholder", "/media/movies");

    await user.click(within(dialog).getByRole("combobox", { name: "Media type" }));
    await user.click(await screen.findByRole("option", { name: "Series" }));

    expect(path).toHaveAttribute("placeholder", "/media/tv");
  });

  describe("closing", () => {
    // The discard prompt finishes mounting in a microtask after Radix's
    // document-level Escape listener, past user-event's act() scope (see
    // guarded-dialog.test.tsx).
    async function pressEscapeOnDirty() {
      await act(async () => {
        fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
      });
    }

    async function openAddDialog() {
      const user = userEvent.setup();
      server.use(http.get("/api/root-folders", () => HttpResponse.json([])));
      renderWithProviders(<RootFoldersGroup />);
      await user.click(await screen.findByRole("button", { name: "Add root folder" }));
      return { user, dialog: await screen.findByRole("dialog", { name: "Add root folder" }) };
    }

    it("closes at once on Escape while nothing is typed", async () => {
      const { user } = await openAddDialog();

      await user.keyboard("{Escape}");

      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    });

    it("asks before discarding a typed path, and reopens empty after Discard", async () => {
      const { user, dialog } = await openAddDialog();
      await user.type(within(dialog).getByLabelText("Path"), "/srv/media");

      await pressEscapeOnDirty();
      const prompt = await screen.findByRole("dialog", { name: "Discard changes?" });
      await user.click(within(prompt).getByRole("button", { name: "Keep editing" }));
      await waitFor(() => expect(prompt).not.toBeInTheDocument());
      expect(within(dialog).getByLabelText("Path")).toHaveValue("/srv/media");

      await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
      await user.click(
        within(await screen.findByRole("dialog", { name: "Discard changes?" })).getByRole(
          "button",
          { name: "Discard" },
        ),
      );
      await waitFor(() =>
        expect(screen.queryByRole("dialog", { name: "Add root folder" })).not.toBeInTheDocument(),
      );

      await user.click(screen.getByRole("button", { name: "Add root folder" }));
      const reopened = await screen.findByRole("dialog", { name: "Add root folder" });
      expect(within(reopened).getByLabelText("Path")).toHaveValue("");
    });

    it("stays open through Escape while the folder is being added", async () => {
      let release: () => void = () => {};
      const created = new Promise<void>((resolve) => {
        release = resolve;
      });
      server.use(
        http.post("/api/root-folders", async () => {
          await created;
          return HttpResponse.json({ ...MOVIE_ROOT, path: "/srv/media" });
        }),
      );
      const { user, dialog } = await openAddDialog();
      await user.type(within(dialog).getByLabelText("Path"), "/srv/media");
      await user.click(within(dialog).getByRole("button", { name: "Add" }));
      await within(dialog).findByRole("button", { name: "Adding…" });

      await pressEscapeOnDirty();

      expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument();
      expect(dialog).toBeInTheDocument();

      release();
      await waitFor(() =>
        expect(screen.queryByRole("dialog", { name: "Add root folder" })).not.toBeInTheDocument(),
      );
    });
  });
});
