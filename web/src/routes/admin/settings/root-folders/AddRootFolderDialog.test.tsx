import { beforeEach, describe, expect, it } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { apiError } from "@/test/fixtures";
import { renderWithProviders } from "@/test/render";
import { MOVIE_ROOT, serveFolders, serveRoots } from "@/test/root-folders";
import { server } from "@/test/server";
import { RootFoldersGroup } from "@/routes/admin/settings/root-folders/RootFoldersGroup";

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

  it("holds Add while the path is blank without a word about it, and sends it trimmed", async () => {
    const user = userEvent.setup();
    let body: unknown = null;
    serveRoots([]);
    server.use(
      http.post("/api/root-folders", async ({ request }) => {
        body = await request.json();
        return HttpResponse.json(MOVIE_ROOT);
      }),
    );
    renderWithProviders(<RootFoldersGroup />);
    await user.click(await screen.findByRole("button", { name: "Add root folder" }));
    const dialog = await screen.findByRole("dialog", { name: "Add root folder" });
    const add = within(dialog).getByRole("button", { name: "Add" });
    expect(add).toBeDisabled();

    await user.type(within(dialog).getByLabelText("Path"), "  ");
    expect(add).toBeDisabled();
    expect(within(dialog).queryByText(/^Path must/)).toBeNull();

    await user.type(within(dialog).getByLabelText("Path"), "/srv/movies ");
    await user.click(add);
    await waitFor(() => expect(body).toEqual({ media_type: "movies", path: "/srv/movies" }));
  });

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

    it("asks before discarding a changed media type, and reopens on Movies", async () => {
      const { user, dialog } = await openAddDialog();
      await user.click(within(dialog).getByRole("combobox", { name: "Media type" }));
      await user.click(await screen.findByRole("option", { name: "Music" }));

      await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
      const prompt = await screen.findByRole("dialog", { name: "Discard changes?" });
      await user.click(within(prompt).getByRole("button", { name: "Discard" }));
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

      await user.click(screen.getByRole("button", { name: "Add root folder" }));
      const reopened = await screen.findByRole("dialog", { name: "Add root folder" });
      expect(within(reopened).getByRole("combobox", { name: "Media type" })).toHaveTextContent(
        "Movies",
      );
    });

    it("reopens empty, with nothing to discard, after a folder was added", async () => {
      server.use(http.post("/api/root-folders", () => HttpResponse.json(MOVIE_ROOT)));
      const { user, dialog } = await openAddDialog();
      await user.type(within(dialog).getByLabelText("Path"), "/srv/media");
      await user.click(within(dialog).getByRole("button", { name: "Add" }));
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

      await user.click(screen.getByRole("button", { name: "Add root folder" }));
      const reopened = await screen.findByRole("dialog", { name: "Add root folder" });
      expect(within(reopened).getByLabelText("Path")).toHaveValue("");
      await user.click(within(reopened).getByRole("button", { name: "Cancel" }));

      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    });

    it("takes no other path while the folder is being added, so it is added once", async () => {
      serveFolders({ "": ["/srv"] });
      let release: () => void = () => {};
      const answered = new Promise<void>((resolve) => {
        release = resolve;
      });
      let adds = 0;
      server.use(
        http.post("/api/root-folders", async () => {
          adds += 1;
          await answered;
          return HttpResponse.json({ ...MOVIE_ROOT, path: "/srv/media" });
        }),
      );
      const { user, dialog } = await openAddDialog();
      const path = within(dialog).getByLabelText("Path");
      const browse = await within(dialog).findByRole("button", { name: "Browse" });
      await user.type(path, "/srv/media");
      await user.click(within(dialog).getByRole("button", { name: "Add" }));
      const adding = await within(dialog).findByRole("button", { name: "Adding…" });

      await user.type(path, "-4k");

      expect(path).toHaveValue("/srv/media");
      expect(browse).toBeDisabled();
      expect(adding).toHaveTextContent("Adding…");
      expect(adding).toBeDisabled();

      release();
      await waitFor(() =>
        expect(screen.queryByRole("dialog", { name: "Add root folder" })).not.toBeInTheDocument(),
      );
      expect(adds).toBe(1);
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
