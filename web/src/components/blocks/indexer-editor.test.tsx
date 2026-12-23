import { useState } from "react";
import { beforeEach, describe, expect, it } from "vitest";
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { useQuery } from "@tanstack/react-query";

import { api, type IndexerView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { NO_INDEXER_USE } from "@/test/fixtures";
import { IndexerEditor, IndexerPane } from "@/components/blocks/indexer-editor";
import { useIndexerEditor } from "@/components/blocks/indexer-editor-state";
import { servePassingTests } from "@/test/connections";
import { DirtyProbe } from "@/test/dirty-probe";
import { allowedRow, GUARD_SENTENCE, serveHomeSwitch, type HomeSwitch } from "@/test/home-network";

const INDEXER: IndexerView = {
  ...NO_INDEXER_USE,
  auth_kind: "none",
  categories: ["2040"],
  created_at: 1700000000,
  enabled: true,
  has_secret: false,
  id: 1,
  kind: "newznab",
  name: "My Indexer",
  priority: 1,
  url: "https://nzb.example",
  health: "healthy",
};

function Harness({ value }: { value?: IndexerView }) {
  const editor = useIndexerEditor({ guardId: () => "sources.indexers" });
  return (
    <>
      <button
        type="button"
        onClick={() => editor.open(value === undefined ? { seed: "new" } : { stored: value })}
      >
        Open editor
      </button>
      {editor.target === null ? null : (
        <section aria-label="Editor">
          <IndexerPane editor={editor} satOut={value?.sit_out != null} />
        </section>
      )}
      {editor.discardDialog}
      <DirtyProbe />
    </>
  );
}

async function renderOpen(user: UserEvent, value?: IndexerView): Promise<void> {
  renderWithProviders(value === undefined ? <Harness /> : <Harness value={value} />);
  await user.click(screen.getByRole("button", { name: "Open editor" }));
}

function editor(): HTMLElement {
  return screen.getByRole("region", { name: "Editor" });
}

function closed(): Promise<void> {
  return waitFor(() => expect(screen.queryByRole("region", { name: "Editor" })).toBeNull());
}

async function chooseType(user: UserEvent, label: string): Promise<void> {
  await user.click(within(editor()).getByRole("combobox", { name: "Type" }));
  await user.click(await screen.findByRole("option", { name: label }));
  await waitFor(() => expect(screen.queryByRole("listbox")).not.toBeInTheDocument());
}

async function fillNameAndUrl(user: UserEvent): Promise<void> {
  await user.type(within(editor()).getByLabelText("Name"), "tracker");
  await user.type(within(editor()).getByLabelText("Address"), "https://tracker.example");
}

async function fillNew(user: UserEvent, type: string): Promise<void> {
  await chooseType(user, type);
  await fillNameAndUrl(user);
  await user.type(within(editor()).getByLabelText("API key"), "k3y");
}

function add(user: UserEvent): Promise<void> {
  return user.click(within(editor()).getByRole("button", { name: "Add indexer" }));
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
        { ...INDEXER, ...captured.body },
        { status: method === "post" ? 201 : 200 },
      );
    }),
  );
  return captured;
}

beforeEach(() => servePassingTests("indexers"));

describe("the indexer pane", () => {
  it("creates a new indexer enabled, with no Enabled switch to turn it off", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/indexers");
    await renderOpen(user);

    expect(within(editor()).queryByRole("switch")).toBeNull();
    await fillNew(user, "Torrent (Torznab)");
    await add(user);

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body).toMatchObject({ name: "tracker", enabled: true });
  });

  it("saves an edit without touching whether the indexer is enabled", async () => {
    const user = userEvent.setup();
    const updated = captureBody("patch", "/api/indexers/1");
    await renderOpen(user, INDEXER);

    const name = within(editor()).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "Renamed");
    await user.click(within(editor()).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(updated.body).not.toBeNull());
    expect(updated.body).toEqual({
      name: "Renamed",
      url: "https://nzb.example",
      priority: 1,
      categories: ["2040"],
    });
    await closed();
  });

  it("reads Type, Address, Sign-in and Searched for, with no categories help", async () => {
    const user = userEvent.setup();
    await renderOpen(user, { ...INDEXER, kind: "rutracker", auth_kind: "form_login" });

    const pane = editor();
    expect(within(pane).getByText("RuTracker")).toBeInTheDocument();
    expect(within(pane).getByLabelText("Address")).toHaveValue("https://nzb.example");
    expect(within(pane).getByRole("combobox", { name: "Sign-in" })).toHaveTextContent(
      "Username and password",
    );
    expect(within(pane).getByRole("group", { name: "Searched for" })).toBeInTheDocument();
    expect(within(pane).queryByText(/Newznab group/)).toBeNull();
  });

  it("shows a stored secret as Saved, with Replace opening its field", async () => {
    const user = userEvent.setup();
    await renderOpen(user, { ...INDEXER, auth_kind: "api_key", has_secret: true });

    expect(within(editor()).getByText("Saved")).toBeInTheDocument();
    expect(within(editor()).queryByLabelText("API key")).toBeNull();
    await user.click(within(editor()).getByRole("button", { name: "Replace API key" }));

    expect(within(editor()).getByLabelText("API key")).toHaveValue("");
  });

  it("asks before Cancel drops a dirty form, and guards the route while dirty", async () => {
    const user = userEvent.setup();
    await renderOpen(user, INDEXER);

    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
    const name = within(editor()).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "Renamed");
    expect(await screen.findByText("Unsaved: sources.indexers")).toBeInTheDocument();

    await user.click(within(editor()).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument(),
    );
    expect(within(editor()).getByLabelText("Name")).toHaveValue("Renamed");

    await user.click(within(editor()).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await closed();
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
  });

  it("closes a clean form from Cancel without asking", async () => {
    const user = userEvent.setup();
    await renderOpen(user, INDEXER);

    await user.click(within(editor()).getByRole("button", { name: "Cancel" }));

    await closed();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("leaves a closed pane clean after a save, and reopens it blank", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/indexers");
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await add(user);

    await waitFor(() => expect(created.body).not.toBeNull());
    await closed();
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Open editor" }));
    expect(within(editor()).getByLabelText("Name")).toHaveValue("");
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
      http.patch("/api/indexers/1", async () => {
        await held;
        return HttpResponse.json(INDEXER);
      }),
    );
    await renderOpen(user, INDEXER);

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

  it("a save with an empty API key focuses the key field", async () => {
    const user = userEvent.setup();
    let posted = false;
    server.use(
      http.post("/api/indexers", () => {
        posted = true;
        return HttpResponse.json(INDEXER, { status: 201 });
      }),
    );
    await renderOpen(user);

    await chooseType(user, "Usenet (Newznab)");
    await fillNameAndUrl(user);
    await add(user);

    expect(await within(editor()).findByText("Required")).toBeInTheDocument();
    expect(within(editor()).getByLabelText("API key")).toHaveFocus();
    expect(posted).toBe(false);
  });
});

describe("the setup wizard's Add indexer dialog", () => {
  function WizardHarness() {
    const [open, setOpen] = useState(true);
    return (
      <>
        <IndexerEditor open={open} onOpenChange={setOpen} guardId="wizard.indexers" />
        <DirtyProbe />
      </>
    );
  }

  it("asks before Escape drops a dirty form, and holds the wizard's guard id", async () => {
    const user = userEvent.setup();
    renderWithProviders(<WizardHarness />);

    const dialog = screen.getByRole("dialog", { name: "Add indexer" });
    await user.type(within(dialog).getByLabelText("Name"), "tracker");
    expect(await screen.findByText("Unsaved: wizard.indexers")).toBeInTheDocument();

    await act(async () => {
      fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    });
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Add indexer" })).not.toBeInTheDocument(),
    );
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
  });

  it("scrolls the fields inside the dialog body", () => {
    renderWithProviders(<WizardHarness />);

    const dialog = screen.getByRole("dialog", { name: "Add indexer" });
    const body = dialog.querySelector('[data-slot="dialog-body"]');
    expect(body).toContainElement(within(dialog).getByLabelText("Name"));
    expect(dialog).not.toHaveClass("overflow-y-auto");
  });
});

function captureProbe(respond: () => Response): { body: Record<string, unknown> | null } {
  const captured: { body: Record<string, unknown> | null } = { body: null };
  server.use(
    http.post("/api/indexers/test", async ({ request }) => {
      captured.body = (await request.json()) as Record<string, unknown>;
      return respond();
    }),
  );
  return captured;
}

function ListedHealth() {
  const { data } = useQuery({
    queryKey: queryKeys.indexers(),
    queryFn: ({ signal }) => api.listIndexers(signal),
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
  const probe = holdProbe("/api/indexers/1/test");
  server.use(http.get("/api/indexers", () => HttpResponse.json([{ ...INDEXER, health }])));
  return {
    release: () => {
      health = "healthy";
      probe.release();
    },
  };
}

describe("the indexer pane's type", () => {
  it("a new indexer has no type until one is chosen", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/indexers");
    await renderOpen(user);

    const type = within(editor()).getByRole("combobox", { name: "Type" });
    expect(type).toHaveTextContent("Choose the indexer type");
    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add indexer" }));

    expect(await within(editor()).findByText("Required")).toBeInTheDocument();
    expect(type).toHaveFocus();
    expect(created.body).toBeNull();
  });

  it("the type list reads Usenet (Newznab) and Torrent (Torznab)", async () => {
    const user = userEvent.setup();
    await renderOpen(user);

    await user.click(within(editor()).getByRole("combobox", { name: "Type" }));

    const options = await screen.findAllByRole("option");
    expect(options.map((option) => option.textContent)).toEqual([
      "Usenet (Newznab)",
      "Torrent (Torznab)",
      "The Pirate Bay",
      "Internet Archive",
      "RuTracker",
      "Soulseek (slskd)",
    ]);
  });

  it("a Usenet indexer offers Movies, TV and Music", async () => {
    const user = userEvent.setup();
    await renderOpen(user);

    await chooseType(user, "Usenet (Newznab)");

    const pane = editor();
    expect(within(pane).getByRole("checkbox", { name: "Movies" })).toBeInTheDocument();
    expect(within(pane).getByRole("checkbox", { name: "TV" })).toBeInTheDocument();
    expect(within(pane).getByRole("checkbox", { name: "Music" })).toBeInTheDocument();
  });

  it("switching to Usenet keeps music categories", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/indexers");
    await renderOpen(user);

    await chooseType(user, "Torrent (Torznab)");
    await user.click(within(editor()).getByRole("checkbox", { name: "Movies" }));
    await fillNew(user, "Usenet (Newznab)");
    await add(user);

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body).toMatchObject({
      kind: "newznab",
      categories: ["5040", "5045", "5070", "3010", "3040"],
    });
  });

  it("a Torrent (Torznab) indexer still offers Music", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/indexers");
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await user.click(within(editor()).getByRole("checkbox", { name: "Movies" }));
    await user.click(within(editor()).getByRole("checkbox", { name: "TV" }));
    await add(user);

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body).toMatchObject({ kind: "torznab", categories: ["3010", "3040"] });
  });

  it("a public site asks for nothing but what it is searched for", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/indexers");
    await renderOpen(user);

    await chooseType(user, "The Pirate Bay");
    for (const label of ["Name", "Address", "Sign-in", "API key"]) {
      expect(within(editor()).queryByLabelText(label)).toBeNull();
    }
    await add(user);

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body).toEqual({
      name: "The Pirate Bay",
      kind: "the_pirate_bay",
      url: "https://apibay.org/",
      priority: 1,
      enabled: true,
      categories: ["2010", "2040", "2045", "2050", "5040", "5045", "5070", "3010", "3040"],
      auth: { kind: "none" },
    });
  });

  it("RuTracker comes with its name and address and asks for the sign-in", async () => {
    const user = userEvent.setup();
    await renderOpen(user);

    await chooseType(user, "RuTracker");

    expect(within(editor()).getByLabelText("Name")).toHaveValue("RuTracker");
    expect(within(editor()).getByLabelText("Address")).toHaveValue("https://rutracker.org/");
    expect(within(editor()).getByRole("combobox", { name: "Sign-in" })).toHaveTextContent(
      "Username and password",
    );
  });

  it("a typed name and address outlive another type, an untouched default does not", async () => {
    const user = userEvent.setup();
    await renderOpen(user);

    await chooseType(user, "RuTracker");
    await chooseType(user, "Torrent (Torznab)");
    expect(within(editor()).getByLabelText("Name")).toHaveValue("");
    expect(within(editor()).getByLabelText("Address")).toHaveValue("");

    await fillNameAndUrl(user);
    await chooseType(user, "Usenet (Newznab)");
    expect(within(editor()).getByLabelText("Name")).toHaveValue("tracker");
    expect(within(editor()).getByLabelText("Address")).toHaveValue("https://tracker.example");
  });

  it("a typed name stays when the next type has a name and an address of its own", async () => {
    const user = userEvent.setup();
    await renderOpen(user);
    await chooseType(user, "Torrent (Torznab)");
    await fillNameAndUrl(user);

    await chooseType(user, "RuTracker");
    expect(within(editor()).getByLabelText("Name")).toHaveValue("tracker");
    expect(within(editor()).getByLabelText("Address")).toHaveValue("https://rutracker.org/");

    await chooseType(user, "Soulseek (slskd)");
    expect(within(editor()).getByLabelText("Name")).toHaveValue("tracker");
    expect(within(editor()).getByLabelText("Address")).toHaveValue("");
  });

  it("asks for at least one tick in the group's own words", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    await renderOpen(user);

    await chooseType(user, "The Pirate Bay");
    for (const media of ["Movies", "TV", "Music"]) {
      await user.click(within(editor()).getByRole("checkbox", { name: media }));
    }
    await add(user);

    expect(await within(editor()).findByText("Tick at least one.")).toBeInTheDocument();
    expect(
      within(editor()).getByRole("group", { name: "Searched for" }),
    ).toHaveAccessibleDescription("Tick at least one.");
    expect(within(editor()).getByRole("checkbox", { name: "Movies" })).toHaveFocus();
    expect(probed.body).toBeNull();
  });
});

describe("a new indexer is tested before it is added", () => {
  function served(answer: () => Response): string[] {
    const calls: string[] = [];
    server.use(
      http.post("/api/indexers/test", () => {
        calls.push("test");
        return answer();
      }),
      http.post("/api/indexers", async ({ request }) => {
        calls.push("add");
        const body = (await request.json()) as Partial<IndexerView>;
        return HttpResponse.json({ ...INDEXER, id: 7, ...body }, { status: 201 });
      }),
      http.post("/api/indexers/7/test", () => {
        calls.push("test 7");
        return answer();
      }),
    );
    return calls;
  }

  it("tests, adds, then gives the stored one its health", async () => {
    const user = userEvent.setup();
    const calls = served(() => HttpResponse.json({ status: "healthy" }));
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await add(user);

    await closed();
    expect(calls).toEqual(["test", "add", "test 7"]);
  });

  it("does not test again what its Test already passed", async () => {
    const user = userEvent.setup();
    const calls = served(() => HttpResponse.json({ status: "healthy" }));
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    await within(editor()).findByText("Answered");
    await add(user);

    await closed();
    expect(calls).toEqual(["test", "add", "test 7"]);
  });

  it("a failure adds nothing until the operator adds it anyway, and tests it once stored", async () => {
    const user = userEvent.setup();
    const calls = served(() =>
      HttpResponse.json({ status: "unhealthy", detail: "HTTP 401 from the indexer" }),
    );
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await add(user);

    expect(await within(editor()).findByText("HTTP 401 from the indexer")).toBeInTheDocument();
    expect(calls).toEqual(["test"]);

    await user.click(within(editor()).getByRole("button", { name: "Add anyway" }));

    await closed();
    await waitFor(() => expect(calls).toEqual(["test", "add", "test 7"]));
  });

  it("a source its site slows down did answer, so it is added", async () => {
    const user = userEvent.setup();
    const calls = served(() => HttpResponse.json({ status: "rate_limited" }));
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await add(user);

    await closed();
    expect(calls).toEqual(["test", "add", "test 7"]);
  });

  it("closing while the Test runs adds nothing", async () => {
    const user = userEvent.setup();
    const calls = served(() => HttpResponse.json({ status: "healthy" }));
    const probe = holdProbe("/api/indexers/test");
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await add(user);
    expect(await within(editor()).findByRole("button", { name: "Testing…" })).toBeDisabled();
    await user.click(within(editor()).getByRole("button", { name: "Cancel" }));
    probe.release();
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    await closed();
    expect(calls).toEqual([]);
  });

  it("offers Add anyway only for a new one", async () => {
    const user = userEvent.setup();
    server.use(
      http.post("/api/indexers/1/test", () => HttpResponse.json({ status: "unhealthy" })),
      http.get("/api/indexers", () => HttpResponse.json([INDEXER])),
    );
    await renderOpen(user, INDEXER);

    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Connection failed.")).toBeInTheDocument();
    expect(within(editor()).queryByRole("button", { name: "Add anyway" })).toBeNull();
  });

  it("the home network's button tests again and adds", async () => {
    const user = userEvent.setup();
    const home = serveHomeSwitch();
    const calls = served(() => home.answer(() => HttpResponse.json({ status: "healthy" })));
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await add(user);
    const allow = await within(editor()).findByRole("button", { name: "Allow home network" });
    expect(within(editor()).queryByRole("button", { name: "Add anyway" })).toBeNull();
    await user.click(allow);

    await closed();
    expect(calls).toEqual(["test", "test", "add", "test 7"]);
  });
});

const SLSKD_NOTE = "Sets slskd up as a source and as a download client.";
const PAIR_NOTE =
  "This slskd is a source and a download client. A new address or key changes both.";

describe("slskd in the indexer pane", () => {
  function serveSlskd(lone: boolean): { calls: string[]; body: Record<string, unknown> | null } {
    const served: { calls: string[]; body: Record<string, unknown> | null } = {
      calls: [],
      body: null,
    };
    const passing = (call: string) => () => {
      served.calls.push(call);
      return HttpResponse.json({ status: "healthy" });
    };
    server.use(
      http.get("/api/download-clients", () =>
        HttpResponse.json(
          lone
            ? [{ id: 9, kind: "soulseek", name: "slskd", indexer_id: null, enabled: false }]
            : [],
        ),
      ),
      http.post("/api/indexers/test", passing("test")),
      http.post("/api/indexers", async ({ request }) => {
        served.calls.push("add");
        served.body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json(
          { ...INDEXER, ...served.body, id: 7, download_client_id: 9 },
          { status: 201 },
        );
      }),
      http.post("/api/indexers/7/test", passing("test source 7")),
      http.post("/api/download-clients/9/test", passing("test client 9")),
    );
    return served;
  }

  async function fillSlskd(user: UserEvent): Promise<void> {
    await chooseType(user, "Soulseek (slskd)");
    await user.type(within(editor()).getByLabelText("Address"), "http://127.0.0.1:5030");
    await user.type(within(editor()).getByLabelText("API key"), "k3y");
  }

  it("says a new one is a client too, and asks where its downloads land", async () => {
    const user = userEvent.setup();
    const served = serveSlskd(false);
    await renderOpen(user);

    expect(screen.queryByText(SLSKD_NOTE)).toBeNull();
    await fillSlskd(user);
    expect(within(editor()).getByText(SLSKD_NOTE)).toBeInTheDocument();
    await add(user);

    const folder = within(editor()).getByLabelText("Downloads directory");
    await waitFor(() => expect(folder).toHaveFocus());
    expect(served.calls).toEqual([]);

    await user.type(folder, " /downloads ");
    await add(user);

    await closed();
    expect(served.body).toMatchObject({ kind: "soulseek", downloads_dir: "/downloads" });
    expect(served.calls).toEqual(["test", "add", "test source 7"]);
  });

  it("does not need the folder of an slskd that is a client already", async () => {
    const user = userEvent.setup();
    const served = serveSlskd(true);
    await renderOpen(user);

    await fillSlskd(user);
    expect(
      await within(editor()).findByText(
        "Leave it empty for the slskd that is already a download client.",
      ),
    ).toBeInTheDocument();
    await add(user);

    await closed();
    expect(served.body).not.toHaveProperty("downloads_dir");
  });

  it("tests both once stored when a failed one is added anyway", async () => {
    const user = userEvent.setup();
    const served = serveSlskd(false);
    server.use(
      http.post("/api/indexers/test", () =>
        HttpResponse.json({
          status: "unhealthy",
          detail: "As a download client: cider can't find the folder /gone.",
        }),
      ),
    );
    await renderOpen(user);

    await fillSlskd(user);
    await user.type(within(editor()).getByLabelText("Downloads directory"), "/gone");
    await add(user);
    expect(await within(editor()).findByText(/^As a download client: /)).toBeInTheDocument();
    await user.click(within(editor()).getByRole("button", { name: "Add anyway" }));

    await closed();
    await waitFor(() => expect(served.calls).toEqual(["add", "test source 7", "test client 9"]));
  });

  it.each([
    ["one that is a client too", 9, true],
    ["one that is a source alone", null, false],
  ])("says before the save what an edit of %s changes", async (_case, client, said) => {
    const user = userEvent.setup();
    await renderOpen(user, {
      ...INDEXER,
      kind: "soulseek",
      auth_kind: "api_key",
      has_secret: true,
      download_client_id: client,
    });

    expect(within(editor()).queryByText(PAIR_NOTE) !== null).toBe(said);
    expect(within(editor()).queryByLabelText("Downloads directory")).toBeNull();
  });
});

describe("the indexer pane's Test", () => {
  it("probes a new indexer's unsaved values and saves nothing", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    await renderOpen(user);

    await fillNew(user, "Usenet (Newznab)");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Answered")).toBeInTheDocument();
    expect(probed.body).toEqual({
      mode: "new",
      indexer: {
        name: "tracker",
        kind: "newznab",
        url: "https://tracker.example",
        priority: 1,
        enabled: true,
        categories: ["2010", "2040", "2045", "2050", "5040", "5045", "5070", "3010", "3040"],
        auth: { kind: "api_key", key: "k3y" },
      },
    });
    expect(screen.getByText("Unsaved: sources.indexers")).toBeInTheDocument();
  });

  it("probes a stored indexer with the unsaved edits applied", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() =>
      HttpResponse.json({ status: "unhealthy", detail: "HTTP 401 from the indexer" }),
    );
    await renderOpen(user, INDEXER);

    const url = within(editor()).getByLabelText("Address");
    await user.clear(url);
    await user.type(url, "https://mirror.example");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("HTTP 401 from the indexer")).toBeInTheDocument();
    expect(within(editor()).getByText("Connection failed.")).toBeInTheDocument();
    expect(probed.body).toEqual({
      mode: "existing",
      id: 1,
      changes: {
        name: "My Indexer",
        url: "https://mirror.example",
        priority: 1,
        categories: ["2040"],
      },
    });
  });

  it.each([
    ["api_key", "API key", "API key", { kind: "api_key", key: "typed" }],
    ["session_cookie", "cookie", "Session cookie", { kind: "session_cookie", cookie: "typed" }],
    ["form_login", "password", "Password", { kind: "form_login", password: "typed" }],
  ])("asks for a stored %s's secret again at a new address", async (auth, word, label, sent) => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    await renderOpen(user, { ...INDEXER, auth_kind: auth, has_secret: true });
    const note = `A new address needs the ${word} again.`;
    expect(within(editor()).queryByText(note)).toBeNull();

    await user.type(within(editor()).getByLabelText("Address"), "/api");

    expect(within(editor()).getByText(note)).toBeInTheDocument();
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Required")).toBeInTheDocument();
    expect(probed.body).toBeNull();

    await user.type(within(editor()).getByLabelText(label), "typed");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Answered")).toBeInTheDocument();
    expect(probed.body).toMatchObject({
      changes: { url: "https://nzb.example/api", auth: sent },
    });
  });

  it("says a source that sat out is back in searches once its Test passes", async () => {
    const user = userEvent.setup();
    server.use(
      http.post("/api/indexers/1/test", () => HttpResponse.json({ status: "healthy" })),
      http.get("/api/indexers", () => HttpResponse.json([INDEXER])),
    );
    await renderOpen(user, {
      ...INDEXER,
      sit_out: {
        cause: "timed_out",
        since: 1700000000,
        until: 1700003600,
        timeouts_in_a_row: 3,
        strikes: 1,
        detail: "timed out",
      },
    });

    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    const verdict = (await within(editor()).findByText("Answered")).closest('[role="status"]');
    expect(verdict).toHaveTextContent("Answered · back in searches");
  });

  it("tests a saved indexer as stored and refreshes the listed health", async () => {
    const user = userEvent.setup();
    let health = "unhealthy";
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([{ ...INDEXER, health }])),
      http.post("/api/indexers/1/test", () => {
        health = "healthy";
        return HttpResponse.json({ status: "healthy" });
      }),
    );
    renderWithProviders(
      <>
        <Harness value={INDEXER} />
        <ListedHealth />
      </>,
    );
    expect(await screen.findByText("Listed: unhealthy")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Open editor" }));

    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Answered")).toBeInTheDocument();
    expect(await screen.findByText("Listed: healthy")).toBeInTheDocument();
  });

  it("a probe that gets no answer reads as a failed Test with its reason", async () => {
    const user = userEvent.setup();
    server.use(http.post("/api/indexers/1/test", () => HttpResponse.error()));
    await renderOpen(user, INDEXER);

    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Test failed.")).toBeInTheDocument();
  });

  it("flags invalid fields instead of probing them", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    await renderOpen(user);

    await chooseType(user, "Torrent (Torznab)");
    await user.type(within(editor()).getByLabelText("Name"), "tracker");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await within(editor()).findByText("Must be a valid URL")).toBeInTheDocument();
    expect(probed.body).toBeNull();
    const url = within(editor()).getByLabelText("Address");
    expect(url).toHaveFocus();

    await user.type(url, "https://tracker.example");

    await waitFor(() => expect(within(editor()).queryByText("Must be a valid URL")).toBeNull());
  });

  it("drops a result once the values it tested change", async () => {
    const user = userEvent.setup();
    captureProbe(() => HttpResponse.json({ status: "healthy" }));
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Answered")).toBeInTheDocument();

    await user.type(within(editor()).getByLabelText("Address"), "/api");

    expect(within(editor()).queryByText("Answered")).toBeNull();
  });

  it("drops a result still in flight when the values it tested change", async () => {
    const user = userEvent.setup();
    const probe = holdProbe("/api/indexers/test");
    await renderOpen(user);

    await fillNew(user, "Torrent (Torznab)");
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Testing…")).toBeInTheDocument();
    await user.type(within(editor()).getByLabelText("Address"), "/api");

    probe.release();

    await waitFor(() => expect(within(editor()).queryByText("Testing…")).toBeNull());
    expect(within(editor()).queryByText("Answered")).toBeNull();
  });

  it("drops a result that lands after the pane closed, and reopens ready to test", async () => {
    const user = userEvent.setup();
    const probe = holdStoredTest();
    renderWithProviders(
      <>
        <Harness value={INDEXER} />
        <ListedHealth />
      </>,
    );
    expect(await screen.findByText("Listed: unhealthy")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Open editor" }));

    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Testing…")).toBeInTheDocument();
    await user.click(within(editor()).getByRole("button", { name: "Cancel" }));
    await closed();
    await user.click(screen.getByRole("button", { name: "Open editor" }));

    expect(within(editor()).getByRole("button", { name: "Test" })).toBeEnabled();
    expect(within(editor()).queryByText("Testing…")).toBeNull();

    probe.release();

    expect(await screen.findByText("Listed: healthy")).toBeInTheDocument();
    expect(within(editor()).queryByText("Answered")).toBeNull();
  });
});

describe("an address on the home network", () => {
  const HOME_URL = "http://192.168.1.20:9696";

  function served(home: HomeSwitch) {
    const calls = { probes: 0, saves: 0 };
    server.use(
      http.post("/api/indexers/test", () => {
        calls.probes += 1;
        return home.answer(() => HttpResponse.json({ status: "healthy" }));
      }),
      http.patch("/api/indexers/1", async ({ request }) => {
        calls.saves += 1;
        const body = (await request.json()) as Partial<IndexerView>;
        return home.answer(() => HttpResponse.json({ ...INDEXER, ...body }));
      }),
    );
    return calls;
  }

  async function typeHomeUrl(user: UserEvent): Promise<void> {
    const url = within(editor()).getByLabelText("Address");
    await user.clear(url);
    await user.type(url, HOME_URL);
  }

  const question = () =>
    within(editor()).findByText(
      (_, element) =>
        element?.tagName === "P" &&
        element.textContent === "192.168.1.20 is on your home network. cider may not reach it yet.",
    );

  it("asks once, in no server sentence, and its button allows it and tests again", async () => {
    const user = userEvent.setup();
    const home = serveHomeSwitch();
    const calls = served(home);
    await renderOpen(user, INDEXER);
    await typeHomeUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Test" }));

    expect(await question()).toBeInTheDocument();
    expect(within(editor()).queryByText(GUARD_SENTENCE)).toBeNull();
    expect(within(editor()).queryByText("Connection failed.")).toBeNull();
    expect(home.puts).toEqual([]);

    await user.click(within(editor()).getByRole("button", { name: "Allow home network" }));

    expect(await within(editor()).findByText("Answered")).toBeInTheDocument();
    expect(home.puts).toEqual([allowedRow()]);
    expect(calls.probes).toBe(2);
    expect(calls.saves).toBe(0);
  });

  it("a refused save asks too, and its button saves", async () => {
    const user = userEvent.setup();
    const calls = served(serveHomeSwitch());
    await renderOpen(user, INDEXER);
    await typeHomeUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Save" }));

    expect(await question()).toBeInTheDocument();
    expect(within(editor()).queryByText(GUARD_SENTENCE)).toBeNull();

    await user.click(within(editor()).getByRole("button", { name: "Allow home network" }));

    await closed();
    expect(calls).toEqual({ probes: 0, saves: 2 });
  });

  it("says when the switch could not be written, the button ready again", async () => {
    const user = userEvent.setup();
    const home = serveHomeSwitch({ failPuts: 1 });
    served(home);
    await renderOpen(user, INDEXER);
    await typeHomeUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    await user.click(await within(editor()).findByRole("button", { name: "Allow home network" }));

    expect(await within(editor()).findByRole("alert")).toHaveTextContent(
      "Couldn't allow your home network.",
    );
    await user.click(within(editor()).getByRole("button", { name: "Allow home network" }));
    expect(await within(editor()).findByText("Answered")).toBeInTheDocument();
  });

  it("an edited address drops the question", async () => {
    const user = userEvent.setup();
    served(serveHomeSwitch());
    await renderOpen(user, INDEXER);
    await typeHomeUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    await question();

    await user.type(within(editor()).getByLabelText("Address"), "/api");

    expect(within(editor()).queryByRole("button", { name: "Allow home network" })).toBeNull();
  });
});
