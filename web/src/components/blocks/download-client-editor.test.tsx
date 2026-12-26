import { useState } from "react";
import { beforeEach, describe, expect, it } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { useQuery } from "@tanstack/react-query";

import { api, type DownloadClientView } from "@/lib/api";
import type { DownloadClientKind } from "@/lib/connections";
import { queryKeys } from "@/lib/queryKeys";
import { serveList, server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import {
  DownloadClientEditor,
  DownloadClientPane,
} from "@/components/blocks/download-client-editor";
import { useDownloadClientEditor } from "@/components/blocks/download-client-editor-state";
import { servePassingTests } from "@/test/connections";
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
  indexer_id: null,
  url: "http://192.168.1.20:8080",
  username: "admin",
};

const SABNZBD_CLIENT: DownloadClientView = {
  auth_kind: "api_key",
  created_at: 1700000000,
  enabled: true,
  has_password: true,
  id: 3,
  kind: "sabnzbd",
  name: "sab",
  path_mappings: [],
  unread_since: null,
  indexer_id: null,
  url: "http://192.168.1.20:8080",
  username: null,
};

function Harness({ value, kind }: { value?: DownloadClientView; kind?: DownloadClientKind }) {
  const [open, setOpen] = useState(true);
  const editor = useDownloadClientEditor({
    guardId: "downloading.download-clients",
    idle: value === undefined ? { seed: kind } : { stored: value },
    onClosed: () => {
      setOpen(false);
      editor.startAnew();
    },
  });
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Open editor
      </button>
      {open ? (
        <section aria-label="Editor">
          <DownloadClientPane editor={editor} />
        </section>
      ) : null}
      {editor.discardDialog}
      <DirtyProbe />
    </>
  );
}

function editor(): HTMLElement {
  return screen.getByRole("region", { name: "Editor" });
}

function closed(): Promise<void> {
  return waitFor(() => expect(screen.queryByRole("region", { name: "Editor" })).toBeNull());
}

async function chooseAuth(user: UserEvent, label: string): Promise<void> {
  await user.click(within(editor()).getByRole("combobox", { name: "Sign-in" }));
  await user.click(await screen.findByRole("option", { name: label }));
  await waitFor(() => expect(screen.queryByRole("listbox")).not.toBeInTheDocument());
}

async function chooseKind(user: UserEvent, label: string): Promise<void> {
  await user.click(within(editor()).getByRole("combobox", { name: "Type" }));
  await user.click(await screen.findByRole("option", { name: label }));
  await waitFor(() => expect(screen.queryByRole("listbox")).not.toBeInTheDocument());
}

async function openMappings(user: UserEvent): Promise<void> {
  await user.click(within(editor()).getByRole("button", { name: /^Path mappings/ }));
}

const FIELD_LABELS = [
  "Type",
  "Name",
  "Address",
  "Sign-in",
  "Username",
  "Password",
  "API key",
  "Downloads directory",
];

function shownFields(): string[] {
  const shown = FIELD_LABELS.filter((label) => within(editor()).queryByLabelText(label) !== null);
  if (within(editor()).queryByRole("button", { name: /^Path mappings/ }) !== null) {
    shown.push("Path mappings");
  }
  return shown;
}

async function typeName(user: UserEvent, name: string): Promise<void> {
  const field = within(editor()).getByLabelText("Name");
  await user.clear(field);
  await user.type(field, name);
}

async function fillNameAndUrl(user: UserEvent): Promise<void> {
  await typeName(user, "qbit");
  await user.type(within(editor()).getByLabelText("Address"), "http://127.0.0.1:8080");
}

function captureBody(
  method: "post" | "patch",
  path: string,
): { body: Record<string, unknown> | null } {
  const captured: { body: Record<string, unknown> | null } = { body: null };
  server.use(
    http[method](path, async ({ request }) => {
      captured.body = (await request.json()) as Record<string, unknown>;
      return HttpResponse.json(
        { ...CLIENT, ...captured.body },
        { status: method === "post" ? 201 : 200 },
      );
    }),
  );
  return captured;
}

beforeEach(() => servePassingTests("download-clients"));

describe("the download-client pane", () => {
  it("labels a new client's kind select Type, and has no Enabled switch", () => {
    renderWithProviders(<Harness />);

    expect(within(editor()).getByRole("combobox", { name: "Type" })).toBeInTheDocument();
    expect(within(editor()).queryByRole("switch")).toBeNull();
  });

  it("shows username and password only for password sign-in", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Harness />);

    expect(within(editor()).queryByLabelText("Username")).toBeNull();
    expect(within(editor()).queryByLabelText("Password")).toBeNull();

    await chooseAuth(user, "Username and password");

    expect(within(editor()).getByLabelText("Username")).toBeInTheDocument();
    expect(within(editor()).getByLabelText("Password")).toBeInTheDocument();
  });

  it("sends no credentials for subnet sign-in, even ones typed before switching to it", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/download-clients");
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await chooseAuth(user, "Username and password");
    await user.type(within(editor()).getByLabelText("Username"), "admin");
    await user.type(within(editor()).getByLabelText("Password"), "hunter2");
    await chooseAuth(user, "No password (local subnet)");
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    await waitFor(() => expect(created.body).not.toBeNull());
    // Partial on purpose: only the credential fields are under test.
    expect(created.body).toMatchObject({ auth_kind: "subnet", username: null, password: null });
  });

  it("switches a password client to subnet and sends no credentials", async () => {
    const user = userEvent.setup();
    const updated = captureBody("patch", "/api/download-clients/1");
    renderWithProviders(<Harness value={CLIENT} />);

    expect(within(editor()).getByLabelText("Username")).toHaveValue("admin");
    await chooseAuth(user, "No password (local subnet)");
    await user.click(within(editor()).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(updated.body).not.toBeNull());
    // Partial on purpose: only the credential fields are under test.
    expect(updated.body).toMatchObject({ auth_kind: "subnet", username: null });
    expect(updated.body).not.toHaveProperty("password");
  });

  it("folds the path mappings under their count, with the client's and cider's paths", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Harness
        value={{ ...CLIENT, path_mappings: [{ remote: "/downloads", local: "/library/dl" }] }}
      />,
    );

    const fold = within(editor()).getByRole("button", { name: /^Path mappings/ });
    expect(fold).toHaveAccessibleName("Path mappings 1");
    expect(fold).toHaveAttribute("aria-expanded", "false");
    expect(within(editor()).queryByLabelText("qBittorrent's path 1")).toBeNull();

    await user.click(fold);

    expect(
      within(editor()).getByText(
        "Only when qBittorrent sees its downloads under another path than cider.",
      ),
    ).toBeInTheDocument();
    expect(within(editor()).getByLabelText("qBittorrent's path 1")).toHaveValue("/downloads");
    expect(within(editor()).getByLabelText("cider's path 1")).toHaveValue("/library/dl");
  });

  it("adds path mappings as the client's and cider's paths", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/download-clients");
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await openMappings(user);
    await user.click(within(editor()).getByRole("button", { name: "Add mapping" }));
    await user.type(within(editor()).getByLabelText("qBittorrent's path 1"), "/downloads");
    await user.type(within(editor()).getByLabelText("cider's path 1"), "/mnt/host/downloads");
    await user.click(within(editor()).getByRole("button", { name: "Add mapping" }));
    await user.type(within(editor()).getByLabelText("qBittorrent's path 2"), "/music");
    await user.type(within(editor()).getByLabelText("cider's path 2"), "/mnt/host/music");
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body?.path_mappings).toEqual([
      { remote: "/downloads", local: "/mnt/host/downloads" },
      { remote: "/music", local: "/mnt/host/music" },
    ]);
  });

  it("lists stored path mappings as rows and drops a removed one", async () => {
    const user = userEvent.setup();
    const updated = captureBody("patch", "/api/download-clients/1");
    renderWithProviders(
      <Harness
        value={{
          ...CLIENT,
          path_mappings: [
            { remote: "/downloads", local: "/mnt/host/downloads" },
            { remote: "/music", local: "/mnt/host/music" },
          ],
        }}
      />,
    );

    await openMappings(user);
    expect(within(editor()).getByLabelText("qBittorrent's path 1")).toHaveValue("/downloads");
    expect(within(editor()).getByLabelText("cider's path 2")).toHaveValue("/mnt/host/music");
    await user.click(within(editor()).getByRole("button", { name: "Remove path mapping 1" }));
    await user.click(within(editor()).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(updated.body).not.toBeNull());
    expect(updated.body?.path_mappings).toEqual([{ remote: "/music", local: "/mnt/host/music" }]);
  });

  it("moves focus to Add mapping when a row's Remove button goes", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <Harness
        value={{
          ...CLIENT,
          path_mappings: [{ remote: "/downloads", local: "/mnt/host/downloads" }],
        }}
      />,
    );

    await openMappings(user);
    await user.click(within(editor()).getByRole("button", { name: "Remove path mapping 1" }));

    expect(within(editor()).queryByLabelText("qBittorrent's path 1")).toBeNull();
    expect(within(editor()).getByRole("button", { name: "Add mapping" })).toHaveFocus();
  });

  it("blocks a save while a path mapping is half filled, the fold kept open", async () => {
    const user = userEvent.setup();
    let posted = false;
    server.use(
      http.post("/api/download-clients", () => {
        posted = true;
        return HttpResponse.json(CLIENT, { status: 201 });
      }),
    );
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await openMappings(user);
    await user.click(within(editor()).getByRole("button", { name: "Add mapping" }));
    await user.type(within(editor()).getByLabelText("qBittorrent's path 1"), "/downloads");
    await user.click(within(editor()).getByRole("button", { name: /^Path mappings/ }));
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    expect(await within(editor()).findByText("Required")).toBeInTheDocument();
    expect(within(editor()).getByLabelText("cider's path 1")).toHaveAttribute(
      "aria-invalid",
      "true",
    );
    expect(posted).toBe(false);
  });

  it("asks before Cancel drops a dirty form, and guards the route while dirty", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Harness value={CLIENT} />);

    const name = within(editor()).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "seedbox");
    expect(await screen.findByText("Unsaved: downloading.download-clients")).toBeInTheDocument();

    await user.click(within(editor()).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument(),
    );
    expect(within(editor()).getByLabelText("Name")).toHaveValue("seedbox");

    await user.click(within(editor()).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await closed();
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
  });

  it("leaves a closed pane clean after a save, and reopens it as new and unsubmitted", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/download-clients");
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));
    await waitFor(() => expect(created.body).not.toBeNull());
    await closed();
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Open editor" }));
    expect(within(editor()).getByLabelText("Name")).toHaveValue("qBittorrent");
    expect(within(editor()).getByLabelText("Address")).toHaveValue("");
    await user.type(within(editor()).getByLabelText("Address"), "h");

    expect(within(editor()).queryByText("Must be a valid URL")).toBeNull();
  });

  it("stays open, its Cancel locked, while a save is in flight", async () => {
    const user = userEvent.setup();
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.patch("/api/download-clients/1", async () => {
        await held;
        return HttpResponse.json(CLIENT);
      }),
    );
    renderWithProviders(<Harness value={CLIENT} />);

    const name = within(editor()).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "Renamed");
    await user.click(within(editor()).getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(within(editor()).getByRole("button", { name: "Save" })).toBeDisabled(),
    );
    expect(within(editor()).getByRole("button", { name: "Cancel" })).toBeDisabled();
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(within(editor()).getByRole("button", { name: "Save" })).toBeDisabled();

    release();
    await closed();
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
  });

  it("SABnzbd asks for an address and an API key only, and sends auth_kind api_key", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/download-clients");
    renderWithProviders(<Harness />);

    await chooseKind(user, "SABnzbd");
    expect(shownFields()).toEqual(["Type", "Name", "Address", "API key", "Path mappings"]);
    expect(
      within(editor()).getByText("Copy its API key from Config → General in SABnzbd."),
    ).toBeInTheDocument();
    expect(within(editor()).getByLabelText("Name")).toHaveValue("SABnzbd");
    await user.type(within(editor()).getByLabelText("Address"), "http://127.0.0.1:8080");
    await user.type(within(editor()).getByLabelText("API key"), "sab-key");
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body).toEqual({
      name: "SABnzbd",
      kind: "sabnzbd",
      url: "http://127.0.0.1:8080",
      auth_kind: "api_key",
      username: null,
      password: "sab-key",
      downloads_dir: null,
      path_mappings: [],
      enabled: true,
    });
  });

  it("NZBGet asks for an address, username and password, and sends auth_kind password", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/download-clients");
    renderWithProviders(<Harness />);

    await chooseKind(user, "NZBGet");
    expect(shownFields()).toEqual([
      "Type",
      "Name",
      "Address",
      "Username",
      "Password",
      "Path mappings",
    ]);
    await typeName(user, "nzbget");
    await user.type(within(editor()).getByLabelText("Address"), "http://127.0.0.1:6789");
    await user.type(within(editor()).getByLabelText("Username"), "nzbget");
    await user.type(within(editor()).getByLabelText("Password"), "tegbzn6789");
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body).toEqual({
      name: "nzbget",
      kind: "nzbget",
      url: "http://127.0.0.1:6789",
      auth_kind: "password",
      username: "nzbget",
      password: "tegbzn6789",
      downloads_dir: null,
      path_mappings: [],
      enabled: true,
    });
  });

  it("the SABnzbd and NZBGet forms have the same steps", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Harness />);
    const credentials = new Set(["Username", "Password", "API key"]);

    await chooseKind(user, "SABnzbd");
    const sabnzbd = shownFields().filter((field) => !credentials.has(field));
    await chooseKind(user, "NZBGet");
    const nzbget = shownFields().filter((field) => !credentials.has(field));

    expect(sabnzbd).toEqual(nzbget);
    expect(sabnzbd).toEqual(["Type", "Name", "Address", "Path mappings"]);
  });

  it("a new NZBGet client needs its username and password", async () => {
    const user = userEvent.setup();
    let posted = false;
    server.use(
      http.post("/api/download-clients", () => {
        posted = true;
        return HttpResponse.json(CLIENT, { status: 201 });
      }),
    );
    renderWithProviders(<Harness />);

    await chooseKind(user, "NZBGet");
    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    expect(await within(editor()).findAllByText("Required")).toHaveLength(2);
    expect(within(editor()).getByLabelText("Username")).toHaveAttribute("aria-invalid", "true");
    expect(posted).toBe(false);
  });

  it("a save with an empty API key focuses the key field", async () => {
    const user = userEvent.setup();
    let posted = false;
    server.use(
      http.post("/api/download-clients", () => {
        posted = true;
        return HttpResponse.json(SABNZBD_CLIENT, { status: 201 });
      }),
    );
    renderWithProviders(<Harness />);

    await chooseKind(user, "SABnzbd");
    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    expect(await within(editor()).findByText("Required")).toBeInTheDocument();
    expect(within(editor()).getByLabelText("API key")).toHaveFocus();
    expect(posted).toBe(false);
  });

  it("switching kind resets the credential fields", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Harness />);

    await chooseKind(user, "NZBGet");
    await user.type(within(editor()).getByLabelText("Username"), "nzbget");
    await user.type(within(editor()).getByLabelText("Password"), "tegbzn6789");
    await chooseKind(user, "SABnzbd");

    expect(within(editor()).getByLabelText("API key")).toHaveValue("");

    await chooseKind(user, "NZBGet");

    expect(within(editor()).getByLabelText("Username")).toHaveValue("");
    expect(within(editor()).getByLabelText("Password")).toHaveValue("");
  });

  it("a new client's name follows its type until the operator types one", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Harness />);
    const name = within(editor()).getByLabelText("Name");
    expect(name).toHaveValue("qBittorrent");

    await chooseKind(user, "Soulseek (slskd)");
    expect(name).toHaveValue("slskd");

    await typeName(user, "attic");
    await chooseKind(user, "NZBGet");
    expect(name).toHaveValue("attic");
  });

  it("editing a stored SABnzbd client reads its type and keeps its key Saved", () => {
    renderWithProviders(<Harness value={SABNZBD_CLIENT} />);

    expect(within(editor()).queryByRole("combobox", { name: "Type" })).toBeNull();
    expect(within(editor()).getByText("SABnzbd")).toBeInTheDocument();
    expect(shownFields()).toEqual(["Name", "Address", "Path mappings"]);
    expect(within(editor()).getByText("Saved")).toBeInTheDocument();
    expect(within(editor()).getByRole("button", { name: "Replace API key" })).toBeInTheDocument();
  });

  it("a blank key on edit keeps the stored secret, and the edit leaves enabled alone", async () => {
    const user = userEvent.setup();
    const updated = captureBody("patch", "/api/download-clients/3");
    renderWithProviders(<Harness value={SABNZBD_CLIENT} />);

    const name = within(editor()).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "usenet");
    await user.click(within(editor()).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(updated.body).not.toBeNull());
    expect(updated.body).toEqual({
      name: "usenet",
      url: "http://192.168.1.20:8080",
      username: null,
      downloads_dir: null,
      path_mappings: [],
    });
  });

  it("starts a new client as the kind it was added as", () => {
    renderWithProviders(<Harness kind="sabnzbd" />);

    expect(within(editor()).getByRole("combobox", { name: "Type" })).toHaveTextContent("SABnzbd");
    expect(within(editor()).getByLabelText("API key")).toBeInTheDocument();
  });
});

describe("the setup wizard's Add download client dialog", () => {
  it("asks before Escape drops a dirty form, under the wizard's guard id", async () => {
    const user = userEvent.setup();
    function WizardHarness() {
      const [open, setOpen] = useState(true);
      return (
        <>
          <DownloadClientEditor
            open={open}
            onOpenChange={setOpen}
            guardId="wizard.download-clients"
          />
          <DirtyProbe />
        </>
      );
    }
    renderWithProviders(<WizardHarness />);

    const dialog = screen.getByRole("dialog", { name: "Add download client" });
    await user.type(within(dialog).getByLabelText("Name"), "qbit");
    expect(await screen.findByText("Unsaved: wizard.download-clients")).toBeInTheDocument();
    await act(async () => {
      fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    });
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Add download client" })).toBeNull(),
    );
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
  });
});

function captureProbe(respond: () => Response): { body: Record<string, unknown> | null } {
  const captured: { body: Record<string, unknown> | null } = { body: null };
  server.use(
    http.post("/api/download-clients/test", async ({ request }) => {
      captured.body = (await request.json()) as Record<string, unknown>;
      return respond();
    }),
  );
  return captured;
}

function ListedHealth() {
  const { data } = useQuery({
    queryKey: queryKeys.downloadClients(),
    queryFn: ({ signal }) => api.listDownloadClients(signal),
  });
  return <p>Listed: {data?.[0]?.health ?? "loading"}</p>;
}

function holdProbe(path: string): { release: () => void } {
  let release: () => void = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  server.use(
    http.post(path, async () => {
      await held;
      return HttpResponse.json({ status: "healthy" });
    }),
  );
  return { release };
}

function holdStoredTest(): { release: () => void } {
  let health = "unhealthy";
  const probe = holdProbe("/api/download-clients/1/test");
  server.use(http.get("/api/download-clients", () => HttpResponse.json([{ ...CLIENT, health }])));
  return {
    release: () => {
      health = "healthy";
      probe.release();
    },
  };
}

describe("a new client is tested before it is added", () => {
  function served(answer: () => Response): string[] {
    const calls: string[] = [];
    server.use(
      http.post("/api/download-clients/test", () => {
        calls.push("test");
        return answer();
      }),
      http.post("/api/download-clients", async ({ request }) => {
        calls.push("add");
        const body = (await request.json()) as Partial<DownloadClientView>;
        return HttpResponse.json({ ...CLIENT, id: 7, ...body }, { status: 201 });
      }),
      http.post("/api/download-clients/7/test", () => {
        calls.push("test 7");
        return answer();
      }),
    );
    return calls;
  }

  it("a passing one is added, its health left to the queue poll", async () => {
    const user = userEvent.setup();
    const calls = served(() => HttpResponse.json({ status: "healthy" }));
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    await closed();
    expect(calls).toEqual(["test", "add"]);
  });

  it("a failed one stays open until it is added anyway, and is then tested once", async () => {
    const user = userEvent.setup();
    const detail = "No answer from 127.0.0.1:8080. Is qBittorrent running there?";
    const calls = served(() => HttpResponse.json({ status: "unhealthy", detail }));
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    expect(await within(editor()).findByText(detail)).toBeInTheDocument();
    expect(calls).toEqual(["test"]);

    await user.click(within(editor()).getByRole("button", { name: "Add anyway" }));

    await closed();
    await waitFor(() => expect(calls).toEqual(["test", "add", "test 7"]));
  });

  it("an edit after a failed Test takes Add anyway back", async () => {
    const user = userEvent.setup();
    served(() => HttpResponse.json({ status: "unhealthy" }));
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));
    await within(editor()).findByRole("button", { name: "Add anyway" });
    await user.type(within(editor()).getByLabelText("Address"), "0");

    expect(within(editor()).queryByRole("button", { name: "Add anyway" })).toBeNull();
  });
});

const SLSKD_CLIENT: DownloadClientView = {
  ...SABNZBD_CLIENT,
  downloads_dir: "/downloads",
  id: 7,
  kind: "soulseek",
  name: "slskd",
  url: "http://127.0.0.1:5030",
};

describe("slskd in the download-client pane", () => {
  it("adds a source too, and gives the source its health before it closes", async () => {
    const user = userEvent.setup();
    const calls: string[] = [];
    const passing = (call: string) => () => {
      calls.push(call);
      return HttpResponse.json({ status: "healthy" });
    };
    server.use(
      http.post("/api/download-clients/test", passing("test")),
      http.post("/api/download-clients", () => {
        calls.push("add");
        return HttpResponse.json({ ...SLSKD_CLIENT, indexer_id: 4 }, { status: 201 });
      }),
      http.post("/api/indexers/4/test", passing("test source 4")),
    );
    renderWithProviders(<Harness kind="soulseek" />);

    expect(
      within(editor()).getByText("Sets slskd up as a source and as a download client."),
    ).toBeInTheDocument();
    await user.type(within(editor()).getByLabelText("Address"), "http://127.0.0.1:5030");
    await user.type(within(editor()).getByLabelText("API key"), "k3y");
    await user.type(within(editor()).getByLabelText("Downloads directory"), "/downloads");
    await user.click(within(editor()).getByRole("button", { name: "Add client" }));

    await closed();
    expect(calls).toEqual(["test", "add", "test source 4"]);
  });

  it.each([
    ["one that is a source too", 4, true],
    ["one that is a client alone", null, false],
  ])("says before the save what an edit of %s changes", (_case, source, said) => {
    renderWithProviders(<Harness value={{ ...SLSKD_CLIENT, indexer_id: source }} />);

    const note = within(editor()).queryByText(
      "This slskd is a source and a download client. A new address or key changes both.",
    );
    expect(note !== null).toBe(said);
  });

  it("re-reads the sources once a save may have changed one", async () => {
    const user = userEvent.setup();
    const loads = serveList("/api/indexers", []);
    server.use(
      http.patch("/api/download-clients/7", () => HttpResponse.json(SLSKD_CLIENT)),
      http.get("/api/setup/status", () => HttpResponse.json({})),
    );
    function Sources() {
      useQuery({ queryKey: queryKeys.indexers(), queryFn: () => api.listIndexers() });
      return null;
    }
    renderWithProviders(
      <>
        <Sources />
        <Harness value={{ ...SLSKD_CLIENT, indexer_id: 4 }} />
      </>,
    );
    await waitFor(() => expect(loads).toHaveLength(1));

    await user.type(within(editor()).getByLabelText("Name"), " 2");
    await user.click(within(editor()).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(loads).toHaveLength(2));
  });
});

describe("the download-client pane's Test", () => {
  it("probes a new client's unsaved values, typed password included, and saves nothing", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await chooseAuth(user, "Username and password");
    await user.type(within(editor()).getByLabelText("Username"), "admin");
    await user.type(within(editor()).getByLabelText("Password"), "hunter2");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Connected")).toBeInTheDocument();
    expect(probed.body).toEqual({
      mode: "new",
      download_client: {
        name: "qbit",
        kind: "qbittorrent",
        url: "http://127.0.0.1:8080",
        auth_kind: "password",
        username: "admin",
        password: "hunter2",
        downloads_dir: null,
        path_mappings: [],
        enabled: true,
      },
    });
    expect(screen.getByText("Unsaved: downloading.download-clients")).toBeInTheDocument();
  });

  it.each([
    ["password", CLIENT, "password", "Password"],
    ["API key", SABNZBD_CLIENT, "API key", "API key"],
  ])("asks for the %s again as soon as the address changes", async (_case, value, word, label) => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    renderWithProviders(<Harness value={value} />);
    const url = within(editor()).getByLabelText("Address");
    const said = () =>
      within(editor()).queryByText(`A new address needs the ${word} again.`) !== null;
    expect(said()).toBe(false);

    await user.type(url, "/");

    expect(said()).toBe(true);
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Required")).toBeInTheDocument();
    expect(within(editor()).getByLabelText(label)).toHaveFocus();
    expect(probed.body).toBeNull();

    await user.type(url, "{Backspace}");

    expect(said()).toBe(false);
    await user.click(within(editor()).getByRole("button", { name: `Replace ${label}` }));
    expect(within(editor()).queryByText("Required")).toBeNull();
    expect(
      within(editor()).getByPlaceholderText("Leave blank to keep current"),
    ).toBeInTheDocument();
  });

  it("probes a stored client with the unsaved edits and shows a refusal inline", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() => apiError(400, "bad_request", "unknown path mapping"));
    renderWithProviders(<Harness value={CLIENT} />);

    await user.type(within(editor()).getByLabelText("Name"), " 2");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("unknown path mapping")).toBeInTheDocument();
    // The stored password is not re-sent: an untouched secret field is omitted,
    // exactly as a save would omit it.
    expect(probed.body).toEqual({
      mode: "existing",
      id: 1,
      changes: {
        name: "qbit 2",
        url: "http://192.168.1.20:8080",
        username: "admin",
        downloads_dir: null,
        path_mappings: [],
      },
    });
  });

  it("a failed Test shows Connection failed. with the plain-language detail beside Test", async () => {
    const user = userEvent.setup();
    const detail =
      "download client authentication failed: SABnzbd rejected the API key. Copy the API key, not the NZB key, from Config → General in SABnzbd.";
    server.use(
      http.post("/api/download-clients/3/test", () =>
        HttpResponse.json({ status: "unhealthy", detail }),
      ),
      http.get("/api/download-clients", () => HttpResponse.json([SABNZBD_CLIENT])),
    );
    renderWithProviders(<Harness value={SABNZBD_CLIENT} />);

    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    const result = await within(editor()).findByText("Connection failed.");
    expect(result.closest('[role="status"]')).toHaveTextContent(detail);
  });

  it("tests a saved client as stored and refreshes the listed health", async () => {
    const user = userEvent.setup();
    let health = "unhealthy";
    server.use(
      http.get("/api/download-clients", () => HttpResponse.json([{ ...CLIENT, health }])),
      http.post("/api/download-clients/1/test", () => {
        health = "healthy";
        return HttpResponse.json({ status: "healthy" });
      }),
    );
    renderWithProviders(
      <>
        <Harness value={CLIENT} />
        <ListedHealth />
      </>,
    );
    expect(await screen.findByText("Listed: unhealthy")).toBeInTheDocument();

    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Connected")).toBeInTheDocument();
    expect(await screen.findByText("Listed: healthy")).toBeInTheDocument();
  });

  it("flags a half-filled path mapping instead of probing it", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await openMappings(user);
    await user.click(within(editor()).getByRole("button", { name: "Add mapping" }));
    await user.type(within(editor()).getByLabelText("qBittorrent's path 1"), "/downloads");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Required")).toBeInTheDocument();
    expect(probed.body).toBeNull();
  });

  it("focuses an invalid field on Test and clears its error once fixed", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    renderWithProviders(<Harness />);

    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Must be a valid URL")).toBeInTheDocument();
    expect(probed.body).toBeNull();
    const url = within(editor()).getByLabelText("Address");
    expect(url).toHaveFocus();

    await user.type(url, "http://127.0.0.1:8080");

    await waitFor(() => expect(within(editor()).queryByText("Must be a valid URL")).toBeNull());
  });

  it("drops a result once the values it tested change", async () => {
    const user = userEvent.setup();
    captureProbe(() => HttpResponse.json({ status: "healthy" }));
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Connected")).toBeInTheDocument();

    await user.type(within(editor()).getByLabelText("Address"), "0");

    expect(within(editor()).queryByText("Connected")).toBeNull();
  });

  it("drops a result still in flight when the values it tested change", async () => {
    const user = userEvent.setup();
    const probe = holdProbe("/api/download-clients/test");
    renderWithProviders(<Harness />);

    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Testing…")).toBeInTheDocument();
    await user.type(within(editor()).getByLabelText("Address"), "0");

    probe.release();

    await waitFor(() => expect(within(editor()).queryByText("Testing…")).toBeNull());
    expect(within(editor()).queryByText("Connected")).toBeNull();
  });

  it("drops a result that lands after the pane closed, and reopens ready to test", async () => {
    const user = userEvent.setup();
    const probe = holdStoredTest();
    renderWithProviders(
      <>
        <Harness value={CLIENT} />
        <ListedHealth />
      </>,
    );
    expect(await screen.findByText("Listed: unhealthy")).toBeInTheDocument();

    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Testing…")).toBeInTheDocument();
    await user.click(within(editor()).getByRole("button", { name: "Cancel" }));
    await closed();
    await user.click(screen.getByRole("button", { name: "Open editor" }));

    expect(within(editor()).getByRole("button", { name: "Test" })).toBeEnabled();
    expect(within(editor()).queryByText("Testing…")).toBeNull();

    probe.release();

    expect(await screen.findByText("Listed: healthy")).toBeInTheDocument();
    expect(within(editor()).queryByText("Connected")).toBeNull();
  });
});
