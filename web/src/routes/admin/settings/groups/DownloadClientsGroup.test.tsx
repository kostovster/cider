import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { DownloadClientView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { stubDesktop, stubWidth } from "@/test/music";
import { makeSettingsMockup } from "@/test/settings";
import { DownloadClientsGroup } from "@/routes/admin/settings/groups/DownloadClientsGroup";
import { DirtyProbe } from "@/test/dirty-probe";
import { apiError } from "@/test/fixtures";

const CLIENT: DownloadClientView = {
  auth_kind: "password",
  created_at: 1700000000,
  enabled: true,
  has_password: true,
  id: 1,
  kind: "qbittorrent",
  name: "qbit",
  path_mappings: [],
  unread_since: null,
  url: "http://192.0.2.20:8080",
  username: "admin",
};

const SOULSEEK_CLIENT: DownloadClientView = {
  auth_kind: "api_key",
  created_at: 1700000000,
  downloads_dir: "/downloads",
  enabled: true,
  has_password: true,
  id: 2,
  kind: "soulseek",
  name: "slskd",
  path_mappings: [],
  unread_since: null,
  url: "http://127.0.0.1:5030",
  username: null,
};

function listAll(opts?: { clients?: DownloadClientView[] }): void {
  server.use(http.get("/api/download-clients", () => HttpResponse.json(opts?.clients ?? [])));
}

const BUSY =
  'Download client "qbit" has 3 active download(s). Deleting it now would mark them ' +
  "failed and search again. Wait until they finish, then try again.";

function serveClients(
  initial: DownloadClientView[],
  opts: { busy?: boolean } = {},
): { rows: DownloadClientView[]; patches: Array<Record<string, unknown>>; deletes: number[] } {
  const backend = {
    rows: initial.map((row) => ({ ...row })),
    patches: [] as Array<Record<string, unknown>>,
    deletes: [] as number[],
  };
  server.use(
    http.get("/api/download-clients", () => HttpResponse.json(backend.rows)),
    http.patch("/api/download-clients/:id", async ({ params, request }) => {
      const body = (await request.json()) as Record<string, unknown>;
      backend.patches.push(body);
      backend.rows = backend.rows.map((row) =>
        row.id === Number(params.id) ? { ...row, ...body } : row,
      );
      return HttpResponse.json(backend.rows.find((row) => row.id === Number(params.id)));
    }),
    http.delete("/api/download-clients/:id", ({ params }) => {
      backend.deletes.push(Number(params.id));
      if (opts.busy) {
        return apiError(409, "conflict", BUSY);
      }
      backend.rows = backend.rows.filter((row) => row.id !== Number(params.id));
      return new HttpResponse(null, { status: 204 });
    }),
  );
  return backend;
}

const EMPTY = "No download clients yet. Add one so cider can download what it finds.";

function row(name: string): HTMLElement {
  const found = screen.getByText(name).closest<HTMLElement>("[data-slot='settings-row']");
  if (found === null) {
    throw new Error(`no row holds ${name}`);
  }
  return found;
}

async function addClient(user: UserEvent, client: string): Promise<HTMLElement> {
  await user.click(screen.getByRole("button", { name: "Add client" }));
  await user.click(await screen.findByRole("menuitem", { name: client }));
  return screen.findByRole("group", { name: /^New / });
}

async function openEdit(user: UserEvent, name: string): Promise<HTMLElement> {
  await user.click(screen.getByRole("button", { name: `Edit ${name}` }));
  return screen.findByRole("group", { name: `Edit ${name}` });
}

async function chooseRowAction(user: UserEvent, name: string, action: string): Promise<void> {
  await user.click(screen.getByRole("button", { name: `Actions for ${name}` }));
  await user.click(await screen.findByRole("menuitem", { name: action }));
}

describe("DownloadClientsGroup", () => {
  beforeEach(() => stubDesktop());
  afterEach(() => vi.useRealTimers());

  it("probes a download client from its row", async () => {
    const user = userEvent.setup();
    listAll({ clients: [CLIENT] });
    let probed = false;
    server.use(
      http.post("/api/download-clients/1/test", () => {
        probed = true;
        return HttpResponse.json({ status: "healthy" });
      }),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    await chooseRowAction(user, "qbit", "Test");
    await waitFor(() => expect(probed).toBe(true));
  });

  it("shows a failed test's detail under the row", async () => {
    const user = userEvent.setup();
    listAll({ clients: [CLIENT] });
    server.use(
      http.post("/api/download-clients/1/test", () =>
        HttpResponse.json({
          status: "unhealthy",
          detail:
            "download client authentication failed: NZBGet rejected the username or password.",
        }),
      ),
    );

    renderWithProviders(
      <>
        <DownloadClientsGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("qbit");
    await chooseRowAction(user, "qbit", "Test");

    expect(await within(row("qbit")).findByRole("alert")).toHaveTextContent(
      "qbit failed the test: download client authentication failed: NZBGet rejected the username or password.",
    );
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("renders the download-client status pill from the real health field", async () => {
    listAll({
      clients: [
        { ...CLIENT, id: 1, name: "Seedbox", health: "healthy" },
        { ...CLIENT, id: 2, name: "Local", health: "unhealthy" },
        { ...CLIENT, id: 3, name: "Fresh", health: null },
      ],
    });

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("Seedbox");

    expect(screen.getByText("Healthy")).toBeInTheDocument();
    expect(screen.getByText("Unhealthy")).toBeInTheDocument();
    // A client cider has not read yet reads as being checked, never a faked status.
    expect(screen.getByText("Checking")).toBeInTheDocument();
  });

  it("turns a new client from Checking to its state by reading it again", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const backend = serveClients([{ ...CLIENT, health: null }]);
    renderWithProviders(<DownloadClientsGroup />);
    expect(await screen.findByText("Checking")).toBeInTheDocument();

    backend.rows = backend.rows.map((row) => ({ ...row, health: "healthy" }));
    await act(() => vi.advanceTimersByTimeAsync(3_000));
    expect(await screen.findByText("Healthy")).toBeInTheDocument();

    backend.rows = backend.rows.map((row) => ({
      ...row,
      health: "unhealthy",
      last_error: "download client unreachable: connection refused",
      unread_since: 1_700_000_000,
    }));
    await act(() => vi.advanceTimersByTimeAsync(3_000));
    expect(screen.getByText("Healthy")).toBeInTheDocument();
    await act(() => vi.advanceTimersByTimeAsync(57_000));
    expect(await screen.findByText("Not answering")).toBeInTheDocument();
  });

  it.each([
    ["desktop", 1440, "192.0.2.20:8080 · since 07:56"],
    ["phone", 390, "Not answering · since 07:56"],
  ])("says since when a client is silent and why, on the %s", async (_layout, width, line) => {
    stubWidth(width);
    const since = new Date();
    since.setHours(7, 56, 0, 0);
    listAll({
      clients: [
        {
          ...CLIENT,
          health: "unhealthy",
          last_error: "download client unreachable: connection refused",
          unread_since: since.getTime() / 1000,
        },
      ],
    });

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    expect(row("qbit")).toHaveTextContent(line);
    expect(within(row("qbit")).getByText("Not answering")).toBeInTheDocument();
    expect(
      within(row("qbit")).getByText("download client unreachable: connection refused"),
    ).toHaveClass("text-status-failed");
  });

  it("shows an unhealthy client's stored last error under its row", async () => {
    listAll({
      clients: [
        {
          ...CLIENT,
          id: 2,
          name: "Local",
          health: "unhealthy",
          last_error: "connection refused",
        },
      ],
    });

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("Local");

    expect(within(row("Local")).getByText("Unhealthy")).toBeInTheDocument();
    expect(within(row("Local")).getByText("connection refused")).toHaveClass("text-status-failed");
  });

  it("edits a download client without rotating the password when blank", async () => {
    const user = userEvent.setup();
    listAll({ clients: [CLIENT] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/download-clients/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...CLIENT, name: "qbit-renamed" });
      }),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    const dialog = await openEdit(user, "qbit");
    const name = within(dialog).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "qbit-renamed");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toMatchObject({ name: "qbit-renamed" });
    expect(body).not.toHaveProperty("password");
    expect(body).not.toHaveProperty("auth_kind");
  });

  it("creates a download client from the add modal", async () => {
    const user = userEvent.setup();
    listAll();
    let body: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/download-clients", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...CLIENT, name: body.name as string }, { status: 201 });
      }),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText(EMPTY);

    const dialog = await addClient(user, "qBittorrent");
    expect(dialog).toHaveAccessibleName("New qBittorrent");
    expect(screen.queryByRole("dialog")).toBeNull();
    await user.type(within(dialog).getByLabelText("Name"), "qbit");
    await user.type(within(dialog).getByLabelText("Address"), "http://127.0.0.1:8080");
    await user.click(within(dialog).getByRole("button", { name: "Add client" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toMatchObject({
      name: "qbit",
      kind: "qbittorrent",
      auth_kind: "subnet",
    });
  });

  it("creates a soulseek download client with api_key + downloads_dir", async () => {
    const user = userEvent.setup();
    listAll();
    let body: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/download-clients", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...SOULSEEK_CLIENT }, { status: 201 });
      }),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText(EMPTY);
    const dialog = await addClient(user, "slskd");

    // slskd config is URL + API key + downloads dir: the torrent-only fields are hidden.
    expect(within(dialog).queryByRole("combobox", { name: "Sign-in" })).toBeNull();
    expect(within(dialog).queryByLabelText("Username")).toBeNull();
    expect(within(dialog).getByLabelText("API key")).toBeInTheDocument();
    expect(within(dialog).getByLabelText("Downloads directory")).toBeInTheDocument();
    expect(within(dialog).getByText("Where slskd puts finished downloads.")).toBeInTheDocument();

    await user.type(within(dialog).getByLabelText("Name"), "slskd");
    await user.type(within(dialog).getByLabelText("Address"), "http://127.0.0.1:5030");
    await user.type(within(dialog).getByLabelText("API key"), "slskd-key");
    await user.type(within(dialog).getByLabelText("Downloads directory"), "/downloads");
    await user.click(within(dialog).getByRole("button", { name: "Add client" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toMatchObject({
      name: "slskd",
      kind: "soulseek",
      auth_kind: "api_key",
      downloads_dir: "/downloads",
      password: "slskd-key",
    });
    expect(body).not.toHaveProperty("category");
  });

  it("blocks a soulseek create with no downloads directory", async () => {
    const user = userEvent.setup();
    listAll();
    let posted = false;
    server.use(
      http.post("/api/download-clients", () => {
        posted = true;
        return HttpResponse.json({ ...SOULSEEK_CLIENT }, { status: 201 });
      }),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText(EMPTY);
    const dialog = await addClient(user, "slskd");
    await user.type(within(dialog).getByLabelText("Name"), "slskd");
    await user.type(within(dialog).getByLabelText("Address"), "http://127.0.0.1:5030");
    await user.type(within(dialog).getByLabelText("API key"), "slskd-key");
    // Downloads directory left blank — the form must reject before any POST.
    await user.click(within(dialog).getByRole("button", { name: "Add client" }));

    await within(dialog).findByText("Required");
    expect(posted).toBe(false);
  });

  it("edits a soulseek client without rotating the API key when blank", async () => {
    const user = userEvent.setup();
    listAll({ clients: [SOULSEEK_CLIENT] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/download-clients/2", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...SOULSEEK_CLIENT, downloads_dir: "/music" });
      }),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("slskd");
    const dialog = await openEdit(user, "slskd");
    const dir = within(dialog).getByLabelText("Downloads directory");
    await user.clear(dir);
    await user.type(dir, "/music");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toMatchObject({ downloads_dir: "/music" });
    // Untouched key: neither the secret nor auth_kind is sent, so the backend
    // keeps the stored API key (omitting auth_kind takes its lenient path).
    expect(body).not.toHaveProperty("password");
    expect(body).not.toHaveProperty("auth_kind");
  });

  it("draws each client as one row with where it is, Edit and a menu of Test, Disable, Delete", async () => {
    const user = userEvent.setup();
    listAll({ clients: [{ ...CLIENT, path_mappings: [{ remote: "/dl", local: "/data" }] }] });

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    expect(row("qbit")).toHaveTextContent("192.0.2.20:8080 · 1 path mapping");
    expect(within(row("qbit")).getByText("192.0.2.20:8080")).toHaveClass("font-mono");
    expect(row("qbit")).not.toHaveTextContent("qBittorrent");
    expect(within(row("qbit")).queryByRole("button", { name: "Test qbit" })).toBeNull();
    expect(within(row("qbit")).getByRole("button", { name: "Edit qbit" })).toBeVisible();
    await user.click(within(row("qbit")).getByRole("button", { name: "Actions for qbit" }));
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Test", "Disable", "Delete"]);
  });

  it("opens a client in place, Test and its verdict inside, the path mappings folded", async () => {
    const user = userEvent.setup();
    const backend = serveClients([
      { ...CLIENT, path_mappings: [{ remote: "/downloads", local: "/library/downloads" }] },
    ]);
    server.use(
      http.post("/api/download-clients/1/test", () => HttpResponse.json({ status: "healthy" })),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    const pane = await openEdit(user, "qbit");
    expect(within(pane).getByRole("button", { name: /^Path mappings/ })).toHaveAttribute(
      "aria-expanded",
      "false",
    );
    await user.click(within(pane).getByRole("button", { name: "Test" }));
    expect(await within(pane).findByText("Connected")).toBeInTheDocument();
    await user.click(within(pane).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(backend.patches).toHaveLength(1));
    await waitFor(() => expect(screen.queryByRole("group", { name: "Edit qbit" })).toBeNull());
  });

  it("asks before Close drops a dirty client pane", async () => {
    const user = userEvent.setup();
    serveClients([CLIENT]);

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    const pane = await openEdit(user, "qbit");
    await user.type(within(pane).getByLabelText("Name"), "-seedbox");
    await user.click(screen.getByRole("button", { name: "Close qbit" }));

    expect(await screen.findByRole("dialog", { name: "Discard changes?" })).toBeInTheDocument();
  });

  it("names where cider sends what it grabs", async () => {
    listAll({ clients: [CLIENT] });

    renderWithProviders(<DownloadClientsGroup />);

    expect(await screen.findByText("Where cider sends what it grabs.")).toBeInTheDocument();
  });

  it("offers each client by protocol in Add client, the kinds already added marked", async () => {
    const user = userEvent.setup();
    listAll({ clients: makeSettingsMockup(new Date()).clients });

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qBittorrent");
    await user.click(screen.getByRole("button", { name: "Add client" }));

    const groups = await screen.findAllByRole("group");
    expect(
      groups.map((group) => group.getAttribute("aria-labelledby") && group.textContent),
    ).toEqual(["TorrentqBittorrentAdded", "UsenetSABnzbdNZBGet", "SoulseekslskdAdded"]);
    expect(screen.getByRole("menuitem", { name: /qBittorrent/ })).toHaveAttribute("data-disabled");
    expect(screen.getByRole("menuitem", { name: "SABnzbd" })).not.toHaveAttribute("data-disabled");
  });

  it("says where each client is and never when it was last checked", async () => {
    listAll({ clients: makeSettingsMockup(new Date()).clients });

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qBittorrent");

    expect(screen.getByRole("heading", { name: "Download clients 2" })).toBeInTheDocument();
    expect(row("qBittorrent")).toHaveTextContent("localhost:8082 · 1 path mapping");
    expect(row("slskd")).toHaveTextContent("Soulseek · 127.0.0.1:5030");
    expect(screen.queryByText(/checked/)).toBeNull();
  });

  it("disables a client after the confirm and shows the Disabled chip", async () => {
    const user = userEvent.setup();
    const backend = serveClients([CLIENT]);

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    await chooseRowAction(user, "qbit", "Disable");
    const dialog = await screen.findByRole("dialog", { name: "Disable qbit?" });
    expect(backend.patches).toEqual([]);
    await user.click(within(dialog).getByRole("button", { name: "Disable" }));

    await waitFor(() => expect(backend.patches).toEqual([{ enabled: false }]));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(await within(row("qbit")).findByText("Disabled")).toBeInTheDocument();
  });

  it("cancelling the disable confirm sends nothing and returns focus to the row menu", async () => {
    const user = userEvent.setup();
    const backend = serveClients([CLIENT]);

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    await chooseRowAction(user, "qbit", "Disable");
    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(backend.patches).toEqual([]);
    expect(within(row("qbit")).queryByText("Disabled")).toBeNull();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Actions for qbit" })).toHaveFocus(),
    );
  });

  it("refreshes the list when a failed disable is closed", async () => {
    const user = userEvent.setup();
    const backend = serveClients([CLIENT]);
    server.use(
      http.patch("/api/download-clients/:id", () => {
        backend.rows = [];
        return apiError(404, "not_found", "download client 1 not found");
      }),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    await chooseRowAction(user, "qbit", "Disable");
    const dialog = await screen.findByRole("dialog", { name: "Disable qbit?" });
    await user.click(within(dialog).getByRole("button", { name: "Disable" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      "download client 1 not found",
    );
    await user.click(within(dialog).getByRole("button", { name: "Close" }));

    expect(await screen.findByText(EMPTY)).toBeInTheDocument();
  });

  it("enables a disabled client without a confirm", async () => {
    const user = userEvent.setup();
    const backend = serveClients([{ ...CLIENT, enabled: false }]);

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("Disabled");

    await chooseRowAction(user, "qbit", "Enable");

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await waitFor(() => expect(backend.patches).toEqual([{ enabled: true }]));
    await waitFor(() => expect(screen.queryByText("Disabled")).not.toBeInTheDocument());
  });

  it("shows the server's message under the row when enabling a client fails", async () => {
    const user = userEvent.setup();
    const backend = serveClients([{ ...CLIENT, enabled: false }]);
    server.use(
      http.patch("/api/download-clients/:id", () =>
        apiError(500, "internal", "database is locked"),
      ),
    );

    renderWithProviders(
      <>
        <DownloadClientsGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("Disabled");

    await chooseRowAction(user, "qbit", "Enable");

    expect(await within(row("qbit")).findByRole("alert")).toHaveTextContent("database is locked");
    expect(backend.rows[0]?.enabled).toBe(false);
    expect(within(row("qbit")).getByText("Disabled")).toBeInTheDocument();
  });

  it("deletes a client only after the confirm, and the row goes", async () => {
    const user = userEvent.setup();
    const backend = serveClients([CLIENT]);

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    await chooseRowAction(user, "qbit", "Delete");
    const dialog = await screen.findByRole("dialog", { name: "Delete qbit?" });
    expect(backend.deletes).toEqual([]);
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));

    await waitFor(() => expect(backend.deletes).toEqual([1]));
    expect(await screen.findByText(EMPTY)).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add client" })).toHaveFocus();
  });

  it("cancelling the delete confirm sends nothing and keeps the row", async () => {
    const user = userEvent.setup();
    const backend = serveClients([CLIENT]);

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    await chooseRowAction(user, "qbit", "Delete");
    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(backend.deletes).toEqual([]);
    expect(row("qbit")).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Actions for qbit" })).toHaveFocus(),
    );
  });

  it("keeps the delete confirm open with the server's count when the client is busy", async () => {
    const user = userEvent.setup();
    const backend = serveClients([CLIENT], { busy: true });

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    await chooseRowAction(user, "qbit", "Delete");
    const dialog = await screen.findByRole("dialog", { name: "Delete qbit?" });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent(BUSY);
    expect(backend.deletes).toEqual([1]);

    await user.click(within(dialog).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(row("qbit")).toBeInTheDocument();
  });

  it("shows a delete that fails after another confirm has replaced its dialog under its row", async () => {
    const user = userEvent.setup();
    serveClients([CLIENT, SOULSEEK_CLIENT]);
    let releaseFirstDelete: () => void = () => {};
    const firstDelete = new Promise<void>((resolve) => {
      releaseFirstDelete = resolve;
    });
    server.use(
      http.delete("/api/download-clients/1", async () => {
        await firstDelete;
        return apiError(500, "internal", "database is locked");
      }),
    );

    renderWithProviders(
      <>
        <DownloadClientsGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("qbit");

    await chooseRowAction(user, "qbit", "Delete");
    const dialog = await screen.findByRole("dialog", { name: "Delete qbit?" });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    // The modal keeps a user off the rows behind it, so open the second
    // confirm past it the way another caller could.
    fireEvent.keyDown(screen.getByRole("button", { name: "Actions for slskd", hidden: true }), {
      key: "Enter",
    });
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete", hidden: true }));
    await screen.findByRole("dialog", { name: "Delete slskd?" });

    releaseFirstDelete();

    expect(await within(row("qbit")).findByRole("alert", { hidden: true })).toHaveTextContent(
      "database is locked",
    );
  });

  it("refreshes the health pill after a row Test", async () => {
    const user = userEvent.setup();
    const backend = serveClients([{ ...CLIENT, health: null }]);
    server.use(
      http.post("/api/download-clients/1/test", () => {
        backend.rows = backend.rows.map((row) => ({ ...row, health: "healthy" }));
        return HttpResponse.json({ status: "healthy" });
      }),
    );

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("Checking");

    await chooseRowAction(user, "qbit", "Test");

    expect(await screen.findByText("Healthy")).toBeInTheDocument();
  });

  it("returns focus to Edit when the pane closes from its Cancel", async () => {
    const user = userEvent.setup();
    serveClients([CLIENT]);

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    const pane = await openEdit(user, "qbit");
    await user.click(within(pane).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("group", { name: "Edit qbit" })).toBeNull());
    await waitFor(() => expect(screen.getByRole("button", { name: "Edit qbit" })).toHaveFocus());
  });

  it("returns focus to Add client when a new client's pane closes", async () => {
    const user = userEvent.setup();
    listAll();

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText(EMPTY);
    const pane = await addClient(user, "NZBGet");
    expect(pane).toHaveAccessibleName("New NZBGet");
    await user.click(within(pane).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("group", { name: /^New / })).toBeNull());
    await waitFor(() => expect(screen.getByRole("button", { name: "Add client" })).toHaveFocus());
  });

  it("returns focus to Edit when a dirty edit is discarded", async () => {
    const user = userEvent.setup();
    serveClients([CLIENT]);

    renderWithProviders(<DownloadClientsGroup />);
    await screen.findByText("qbit");

    const pane = await openEdit(user, "qbit");
    await user.type(within(pane).getByLabelText("Name"), "-seedbox");
    await user.click(within(pane).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    await waitFor(() => expect(screen.queryByRole("group", { name: "Edit qbit" })).toBeNull());
    await waitFor(() => expect(screen.getByRole("button", { name: "Edit qbit" })).toHaveFocus());
  });
});

describe("DownloadClientsGroup deleting the client its pane holds", () => {
  it("closes the pane and leaves no unsaved edits once the open client is deleted", async () => {
    stubWidth(390);
    const user = userEvent.setup();
    const backend = serveClients([CLIENT, SOULSEEK_CLIENT]);

    renderWithProviders(
      <>
        <DownloadClientsGroup />
        <DirtyProbe />
      </>,
    );
    await user.click(await screen.findByRole("button", { name: /^qbit/ }));
    const pane = await screen.findByRole("group", { name: "Edit qbit" });
    await user.type(within(pane).getByRole("textbox", { name: "Name" }), " renamed");
    expect(screen.getByText("Unsaved: downloading.download-clients")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Actions for qbit" }));
    await user.click(await screen.findByRole("menuitem", { name: "Delete" }));
    await user.click(await screen.findByRole("button", { name: "Delete" }));

    await waitFor(() => expect(backend.deletes).toEqual([1]));
    await waitFor(() => expect(screen.queryByText("qbit")).toBeNull());
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Edit qbit" })).toBeNull();
  });
});
