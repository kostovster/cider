import { useState } from "react";
import { describe, expect, it } from "vitest";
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

describe("the indexer pane", () => {
  it("creates a new indexer enabled, with no Enabled switch to turn it off", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/indexers");
    await renderOpen(user);

    expect(within(editor()).queryByRole("switch")).toBeNull();
    await chooseType(user, "Torrent (Torznab)");
    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add indexer" }));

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

    await chooseType(user, "Torrent (Torznab)");
    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add indexer" }));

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
    await user.click(within(editor()).getByRole("combobox", { name: "Sign-in" }));
    await user.click(await screen.findByRole("option", { name: "API key" }));
    await waitFor(() => expect(screen.queryByRole("listbox")).not.toBeInTheDocument());
    await user.click(within(editor()).getByRole("button", { name: "Add indexer" }));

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
        <IndexerEditor
          open={open}
          onOpenChange={setOpen}
          onSaved={() => {}}
          guardId="wizard.indexers"
        />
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
    await user.click(within(editor()).getByRole("checkbox", { name: "Music" }));
    await user.click(within(editor()).getByRole("checkbox", { name: "TV" }));
    await chooseType(user, "Usenet (Newznab)");
    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add indexer" }));

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body).toMatchObject({
      kind: "newznab",
      categories: ["3010", "3040", "5040", "5045", "5070"],
    });
  });

  it("a Torrent (Torznab) indexer still offers Music", async () => {
    const user = userEvent.setup();
    const created = captureBody("post", "/api/indexers");
    await renderOpen(user);

    await chooseType(user, "Torrent (Torznab)");
    await user.click(within(editor()).getByRole("checkbox", { name: "Music" }));
    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Add indexer" }));

    await waitFor(() => expect(created.body).not.toBeNull());
    expect(created.body).toMatchObject({ kind: "torznab", categories: ["3010", "3040"] });
  });
});

describe("the indexer pane's Test", () => {
  it("probes a new indexer's unsaved values and saves nothing", async () => {
    const user = userEvent.setup();
    const probed = captureProbe(() => HttpResponse.json({ status: "healthy" }));
    await renderOpen(user);

    await chooseType(user, "Usenet (Newznab)");
    await fillNameAndUrl(user);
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
        categories: [],
        auth: { kind: "none" },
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

    await chooseType(user, "Torrent (Torznab)");
    await fillNameAndUrl(user);
    await user.click(within(editor()).getByRole("button", { name: "Test" }));
    expect(await within(editor()).findByText("Answered")).toBeInTheDocument();

    await user.type(within(editor()).getByLabelText("Address"), "/api");

    expect(within(editor()).queryByText("Answered")).toBeNull();
  });

  it("drops a result still in flight when the values it tested change", async () => {
    const user = userEvent.setup();
    const probe = holdProbe("/api/indexers/test");
    await renderOpen(user);

    await chooseType(user, "Torrent (Torznab)");
    await fillNameAndUrl(user);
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
