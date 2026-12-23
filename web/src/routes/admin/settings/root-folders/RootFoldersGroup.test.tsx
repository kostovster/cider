import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import { useHome } from "@/hooks/useHome";
import { useScanStatus } from "@/hooks/useLibraryScan";
import { apiError } from "@/test/fixtures";
import { makeLibraryMockup, makeLibraryRoots } from "@/test/library";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { MOVIE_ROOT, NOW, serveFolders, serveRoots } from "@/test/root-folders";
import { server } from "@/test/server";
import { RootFoldersGroup } from "@/routes/admin/settings/root-folders/RootFoldersGroup";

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
