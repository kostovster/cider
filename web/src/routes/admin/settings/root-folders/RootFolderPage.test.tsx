import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Route, Routes } from "react-router";

import { apiError } from "@/test/fixtures";
import { makeLibraryRoots } from "@/test/library";
import { renderWithProviders } from "@/test/render";
import { MOVIE_ROOT, NOW, serveRoots } from "@/test/root-folders";
import { server } from "@/test/server";
import { Where } from "@/test/where";
import { RootFolderPage } from "@/routes/admin/settings/root-folders/RootFolderPage";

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
