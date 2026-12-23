import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { AuthInput, IndexerView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { NO_INDEXER_USE, apiError } from "@/test/fixtures";
import { stubDesktop, stubWidth } from "@/test/music";
import { makeSettingsMockup } from "@/test/settings";
import { IndexersGroup } from "@/routes/admin/settings/groups/IndexersGroup";
import { servePassingTests } from "@/test/connections";
import { DirtyProbe } from "@/test/dirty-probe";

const INDEXER: IndexerView = {
  ...NO_INDEXER_USE,
  auth_kind: "none",
  categories: ["2000"],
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

interface IndexerCreatedBody {
  name: string;
  kind: string;
  priority: number;
  enabled: boolean;
  categories: string[];
  auth: AuthInput;
}

function listAll(opts?: { indexers?: IndexerView[] }): void {
  server.use(http.get("/api/indexers", () => HttpResponse.json(opts?.indexers ?? [])));
}

function gate<T>(): { wait: Promise<T>; open: (value: T) => void } {
  let open: (value: T) => void = () => {};
  const wait = new Promise<T>((resolve) => {
    open = resolve;
  });
  return { wait, open };
}

// A stateful indexer list: PATCH and DELETE change what the next GET returns.
function serveIndexers(initial: IndexerView[]): {
  rows: IndexerView[];
  patches: Array<Record<string, unknown>>;
  deletes: number[];
} {
  const backend = {
    rows: initial.map((row) => ({ ...row })),
    patches: [] as Array<Record<string, unknown>>,
    deletes: [] as number[],
  };
  server.use(
    http.get("/api/indexers", () => HttpResponse.json(backend.rows)),
    http.patch("/api/indexers/:id", async ({ params, request }) => {
      const body = (await request.json()) as Record<string, unknown>;
      backend.patches.push(body);
      backend.rows = backend.rows.map((row) =>
        row.id === Number(params.id) ? { ...row, ...body } : row,
      );
      return HttpResponse.json(backend.rows.find((row) => row.id === Number(params.id)));
    }),
    http.delete("/api/indexers/:id", ({ params }) => {
      backend.deletes.push(Number(params.id));
      backend.rows = backend.rows.filter((row) => row.id !== Number(params.id));
      return new HttpResponse(null, { status: 204 });
    }),
  );
  return backend;
}

async function chooseType(user: UserEvent, dialog: HTMLElement, label: string): Promise<void> {
  await user.click(within(dialog).getByRole("combobox", { name: "Type" }));
  await user.click(await screen.findByRole("option", { name: label }));
  await waitFor(() => expect(screen.queryByRole("listbox")).not.toBeInTheDocument());
}

function row(name: string): HTMLElement {
  const title = screen.getByText(name);
  const found = title.closest<HTMLElement>("[data-slot='settings-row']");
  if (found === null) {
    throw new Error(`no row holds ${name}`);
  }
  return found;
}

async function chooseSignIn(user: UserEvent, dialog: HTMLElement, label: string): Promise<void> {
  await user.click(within(dialog).getByRole("combobox", { name: "Sign-in" }));
  await user.click(await screen.findByRole("option", { name: label }));
  await waitFor(() => expect(screen.queryByRole("listbox")).not.toBeInTheDocument());
}

async function chooseRowAction(user: UserEvent, name: string, action: string): Promise<void> {
  await user.click(screen.getByRole("button", { name: `Actions for ${name}` }));
  await user.click(await screen.findByRole("menuitem", { name: action }));
}

async function openEdit(user: UserEvent, name: string): Promise<HTMLElement> {
  await user.click(screen.getByRole("button", { name: `Edit ${name}` }));
  return screen.findByRole("group", { name: `Edit ${name}` });
}

async function openNew(user: UserEvent): Promise<HTMLElement> {
  await user.click(screen.getByRole("button", { name: "Add indexer" }));
  return screen.findByRole("group", { name: "New indexer" });
}

describe("IndexersGroup", () => {
  beforeEach(() => {
    stubDesktop();
    servePassingTests("indexers");
  });

  it("renders the indexer status pill from the real health field", async () => {
    listAll({
      indexers: [
        { ...INDEXER, id: 1, name: "Green", health: "healthy" },
        { ...INDEXER, id: 2, name: "Failing", health: "unhealthy" },
        { ...INDEXER, id: 3, name: "Fresh", health: null },
      ],
    });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("Green");

    expect(screen.getByText("Healthy")).toBeInTheDocument();
    expect(screen.getByText("Unhealthy")).toBeInTheDocument();
    expect(screen.getByText("Unknown")).toBeInTheDocument();
  });

  function sittingOut(
    cause: NonNullable<IndexerView["sit_out"]>["cause"],
    overrides: Partial<IndexerView> = {},
  ): IndexerView {
    const today = (hours: number, minutes: number) => {
      const at = new Date();
      at.setHours(hours, minutes, 0, 0);
      return at.getTime() / 1000;
    };
    return {
      ...INDEXER,
      id: 2,
      name: "RuTracker",
      health: cause === "rate_limited" ? "healthy" : "unhealthy",
      sit_out: {
        cause,
        since: today(0, 5),
        until: today(23, 59),
        strikes: 1,
        detail: "indexer unreachable: connection refused",
        timeouts_in_a_row: 0,
      },
      ...overrides,
    };
  }

  it("shows a failing run's chip, its stored reason in red and when cider checks again", async () => {
    listAll({ indexers: [sittingOut("unreachable")] });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("RuTracker");

    const failing = row("RuTracker");
    expect(within(failing).getByText("Unreachable")).toBeInTheDocument();
    expect(within(failing).getByText("indexer unreachable: connection refused")).toHaveClass(
      "text-status-failed",
    );
    expect(
      within(failing).getByText("Since 00:05 · cider checks it again at 23:59"),
    ).toBeInTheDocument();
  });

  it("says an indexer its site slows down is waited out, from the served time", async () => {
    listAll({ indexers: [sittingOut("rate_limited", { id: 3, name: "The Pirate Bay" })] });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("The Pirate Bay");

    expect(within(row("The Pirate Bay")).getByText("Slowed down")).toBeInTheDocument();
    expect(
      within(row("The Pirate Bay")).getByText("Slowed down by the site until 23:59"),
    ).toBeInTheDocument();
  });

  it("shows a parked source as Parked, its bot protection muted, with no test search", async () => {
    listAll({ indexers: [sittingOut("challenged")] });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("RuTracker");

    const parked = row("RuTracker");
    expect(within(parked).getByText("Parked")).toBeInTheDocument();
    expect(
      within(parked).getByText("Blocked by the site's bot protection; cider never works around it"),
    ).toHaveClass("text-muted-foreground");
    expect(within(parked).queryByRole("button", { name: /^Test/ })).toBeNull();
  });

  it.each([
    ["timed_out", "Test search RuTracker", "default"],
    ["auth_refused", "Test RuTracker", "outline"],
    ["unreachable", "Test RuTracker", "outline"],
    ["malformed", "Test RuTracker", "outline"],
    ["failed", "Test RuTracker", "outline"],
    ["blocked", "Test RuTracker", "outline"],
  ] as const)(
    "gives a row sitting out for %s its fix beside Edit",
    async (cause, name, variant) => {
      listAll({ indexers: [sittingOut(cause)] });

      renderWithProviders(<IndexersGroup />);
      await screen.findByText("RuTracker");

      const fix = within(row("RuTracker")).getByRole("button", { name });
      expect(fix).toHaveAttribute("data-variant", variant);
      expect(
        within(row("RuTracker")).getByRole("button", { name: "Edit RuTracker" }),
      ).toBeVisible();
    },
  );

  it.each(["rate_limited", "challenged"] as const)(
    "gives a row sitting out for %s no Test, as cider waits it out",
    async (cause) => {
      listAll({ indexers: [sittingOut(cause)] });

      renderWithProviders(<IndexersGroup />);
      await screen.findByText("RuTracker");

      expect(within(row("RuTracker")).queryByRole("button", { name: /^Test/ })).toBeNull();
    },
  );

  it("shows a disabled indexer's run as Disabled, with no reason", async () => {
    listAll({ indexers: [sittingOut("unreachable", { enabled: false })] });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("RuTracker");

    const off = row("RuTracker");
    expect(within(off).getByText("Disabled")).toBeInTheDocument();
    expect(within(off).queryByText("indexer unreachable: connection refused")).toBeNull();
  });

  it("toasts that a source whose run a passing test ended is back in searches", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [sittingOut("auth_refused")] });
    server.use(http.post("/api/indexers/2/test", () => HttpResponse.json({ status: "healthy" })));

    renderWithProviders(
      <>
        <IndexersGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("RuTracker");

    await user.click(screen.getByRole("button", { name: "Test RuTracker" }));
    expect(await screen.findByText("RuTracker answered and is back in searches")).toBeVisible();
  });

  it("shows an error state when the indexer list fails to load", async () => {
    server.use(http.get("/api/indexers", () => new HttpResponse(null, { status: 500 })));

    renderWithProviders(<IndexersGroup />);
    expect(await screen.findByText("Couldn't load the indexers")).toBeInTheDocument();
  });

  it("probes an indexer from its row's Test", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [INDEXER] });
    let probed = false;
    server.use(
      http.post("/api/indexers/1/test", () => {
        probed = true;
        return HttpResponse.json({ status: "healthy" });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Test");
    await waitFor(() => expect(probed).toBe(true));
  });

  it("creates an indexer with no auth and default enabled from the add modal", async () => {
    const user = userEvent.setup();
    listAll();
    let created: IndexerCreatedBody | null = null;
    server.use(
      http.post("/api/indexers", async ({ request }) => {
        created = (await request.json()) as IndexerCreatedBody;
        return HttpResponse.json({ ...INDEXER, name: created.name }, { status: 201 });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("No indexers yet.");

    const dialog = await openNew(user);
    // The foot's Test button probes unsaved values, so it works before the first save.
    expect(within(dialog).getByRole("button", { name: "Test" })).toBeEnabled();
    await chooseType(user, dialog, "Usenet (Newznab)");
    await user.type(within(dialog).getByLabelText("Name"), "New Indexer");
    await user.type(within(dialog).getByLabelText("Address"), "https://new.example");
    await chooseSignIn(user, dialog, "None");
    await user.click(within(dialog).getByRole("button", { name: "Add indexer" }));

    await waitFor(() => expect(created).not.toBeNull());
    expect(created).toMatchObject({ name: "New Indexer", kind: "newznab", enabled: true });
    expect((created as unknown as IndexerCreatedBody).auth).toEqual({ kind: "none" });
  });

  it("ticks TV and sends the whole TV code block in the create body", async () => {
    const user = userEvent.setup();
    listAll();
    let created: IndexerCreatedBody | null = null;
    server.use(
      http.post("/api/indexers", async ({ request }) => {
        created = (await request.json()) as IndexerCreatedBody;
        return HttpResponse.json({ ...INDEXER, name: created.name }, { status: 201 });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("No indexers yet.");

    const dialog = await openNew(user);
    await chooseType(user, dialog, "Torrent (Torznab)");
    await user.type(within(dialog).getByLabelText("Name"), "Tracker");
    await user.type(within(dialog).getByLabelText("Address"), "https://t.example");

    await chooseSignIn(user, dialog, "None");

    await user.click(within(dialog).getByLabelText("TV"));
    await user.click(within(dialog).getByLabelText("Movies"));
    await user.click(within(dialog).getByLabelText("Music"));
    await user.click(within(dialog).getByLabelText("TV"));

    await user.click(within(dialog).getByRole("button", { name: "Add indexer" }));

    await waitFor(() => expect(created).not.toBeNull());
    // The parent alone is not enough: the tracker adapters translate by exact
    // code, so the picker writes every child the enum models for the block.
    expect((created as unknown as IndexerCreatedBody).categories).toEqual(["5040", "5045", "5070"]);
  });

  it("preserves operator-set codes when another media type is ticked", async () => {
    const user = userEvent.setup();
    // 5070 (anime) is a narrower child than the picker offers, and 9999 is a
    // tracker numbering its own way. Neither may be dropped by a UI save.
    listAll({ indexers: [{ ...INDEXER, categories: ["5030", "9999"] }] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/indexers/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json(INDEXER);
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");
    const dialog = await openEdit(user, "My Indexer");

    // 5030 is a real Newznab TV code the picker does not write, and 9999 is a
    // tracker numbering its own way. Ticking Movies must touch neither.
    // 5030 also proves block coverage: TV reads as carried from a code the
    // picker never writes.
    expect(within(dialog).getByLabelText("TV")).toBeChecked();
    expect(within(dialog).getByLabelText("Movies")).not.toBeChecked();
    await user.click(within(dialog).getByLabelText("Movies"));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect((body as unknown as { categories: string[] }).categories).toEqual([
      "5030",
      "9999",
      "2010",
      "2040",
      "2045",
      "2050",
    ]);
  });

  it("drops the whole block when a media type is unticked", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [{ ...INDEXER, categories: ["2000", "2040", "5030", "9999"] }] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/indexers/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json(INDEXER);
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");
    const dialog = await openEdit(user, "My Indexer");

    await user.click(within(dialog).getByLabelText("Movies"));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    // Every movie code goes, parent included — "does not carry movies" has to
    // take the narrower children with it — while the TV block and the
    // out-of-block code are untouched.
    expect((body as unknown as { categories: string[] }).categories).toEqual(["5030", "9999"]);
  });

  it("saves nothing while every media type is unticked, and says to tick one", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [{ ...INDEXER, categories: ["2040"] }] });
    let saves = 0;
    server.use(
      http.patch("/api/indexers/1", () => {
        saves += 1;
        return HttpResponse.json(INDEXER);
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");
    const dialog = await openEdit(user, "My Indexer");

    await user.click(within(dialog).getByLabelText("Movies"));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    expect(await within(dialog).findByText("Tick at least one.")).toBeInTheDocument();
    expect(saves).toBe(0);
  });

  it("treats a non-digit stored code as out of every media block", async () => {
    const user = userEvent.setup();
    // "2e3" is Number()-parseable as 2000 but is not a Newznab code; reading it
    // as a movies code would tick Movies on a tracker that carries none.
    listAll({ indexers: [{ ...INDEXER, categories: ["2e3"] }] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/indexers/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json(INDEXER);
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");
    const dialog = await openEdit(user, "My Indexer");

    expect(within(dialog).getByLabelText("Movies")).not.toBeChecked();
    await user.click(within(dialog).getByLabelText("Movies"));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect((body as unknown as { categories: string[] }).categories).toEqual([
      "2e3",
      "2010",
      "2040",
      "2045",
      "2050",
    ]);
  });

  it("leaves categories untouched when the picker is never used", async () => {
    const user = userEvent.setup();
    const stored = ["3010", "3040", "9999"];
    listAll({ indexers: [{ ...INDEXER, kind: "torznab", categories: stored }] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/indexers/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json(INDEXER);
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");
    const dialog = await openEdit(user, "My Indexer");

    // A music tracker configured with children and no 3000 must read as
    // carrying music, and a save that never touches the control must be a no-op
    // on the stored codes.
    expect(within(dialog).getByLabelText("Music")).toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect((body as unknown as { categories: string[] }).categories).toEqual(stored);
  });

  it("creates a soulseek indexer with api_key auth and no categories field", async () => {
    const user = userEvent.setup();
    listAll();
    let created: IndexerCreatedBody | null = null;
    server.use(
      http.post("/api/indexers", async ({ request }) => {
        created = (await request.json()) as IndexerCreatedBody;
        return HttpResponse.json(
          { ...INDEXER, kind: "soulseek", name: created.name },
          { status: 201 },
        );
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("No indexers yet.");
    const dialog = await openNew(user);

    await user.click(within(dialog).getByRole("combobox", { name: "Type" }));
    await user.click(await screen.findByRole("option", { name: "Soulseek (slskd)" }));

    // slskd authenticates only by API key: the auth selector and the category
    // editor are hidden for the kind, and the API-key field is shown.
    expect(within(dialog).queryByRole("combobox", { name: "Sign-in" })).toBeNull();
    expect(within(dialog).queryByRole("button", { name: "Add" })).toBeNull();
    expect(within(dialog).getByLabelText("API key")).toBeInTheDocument();

    await user.type(within(dialog).getByLabelText("Address"), "http://127.0.0.1:5030");
    await user.type(within(dialog).getByLabelText("API key"), "slskd-key");
    await user.type(within(dialog).getByLabelText("Downloads directory"), "/downloads");
    await user.click(within(dialog).getByRole("button", { name: "Add indexer" }));

    await waitFor(() => expect(created).not.toBeNull());
    expect(created).toMatchObject({
      name: "slskd",
      kind: "soulseek",
      downloads_dir: "/downloads",
    });
    expect((created as unknown as IndexerCreatedBody).auth).toEqual({
      kind: "api_key",
      key: "slskd-key",
    });
    expect((created as unknown as IndexerCreatedBody).categories).toEqual([]);
  });

  const credentialScenarios: {
    label: string;
    fill: (dialog: HTMLElement) => Promise<void>;
    expected: AuthInput;
  }[] = [
    {
      label: "API key",
      fill: async (dialog) => {
        await userEvent.setup().type(within(dialog).getByLabelText("API key"), "abc123");
      },
      expected: { kind: "api_key", key: "abc123" },
    },
    {
      label: "Session cookie",
      fill: async (dialog) => {
        await userEvent.setup().type(within(dialog).getByLabelText("Session cookie"), "sid=1");
      },
      expected: { kind: "session_cookie", cookie: "sid=1" },
    },
    {
      label: "Captcha-gated cookie",
      fill: async (dialog) => {
        await userEvent.setup().type(within(dialog).getByLabelText("Provisioned cookie"), "cf=2");
      },
      expected: { kind: "captcha_gated_cookie", cookie: "cf=2" },
    },
    {
      label: "Username and password",
      fill: async (dialog) => {
        const user = userEvent.setup();
        await user.type(within(dialog).getByLabelText("Username"), "alice");
        await user.type(within(dialog).getByLabelText("Password"), "s3cret");
      },
      expected: { kind: "form_login", username: "alice", password: "s3cret" },
    },
  ];

  // One test per auth kind, so each full create flow has its own time budget.
  it.each(credentialScenarios)(
    "renders the $label credential input and POSTs its payload",
    async (scenario) => {
      const user = userEvent.setup();
      listAll();
      let created: IndexerCreatedBody | null = null;
      server.use(
        http.post("/api/indexers", async ({ request }) => {
          created = (await request.json()) as IndexerCreatedBody;
          return HttpResponse.json({ ...INDEXER, name: created.name }, { status: 201 });
        }),
      );

      renderWithProviders(<IndexersGroup />);
      await screen.findByText("No indexers yet.");
      const dialog = await openNew(user);
      await chooseType(user, dialog, "Torrent (Torznab)");
      await user.type(within(dialog).getByLabelText("Name"), "Tracker");
      await user.type(within(dialog).getByLabelText("Address"), "https://t.example");

      await user.click(within(dialog).getByRole("combobox", { name: "Sign-in" }));
      await user.click(await screen.findByRole("option", { name: scenario.label }));
      await scenario.fill(dialog);

      await user.click(within(dialog).getByRole("button", { name: "Add indexer" }));

      await waitFor(() => expect(created).not.toBeNull());
      expect((created as unknown as IndexerCreatedBody).auth).toEqual(scenario.expected);
    },
  );

  it("edits an indexer from the pencil, keeping the secret when the field is blank", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [{ ...INDEXER, auth_kind: "api_key", has_secret: true }] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/indexers/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...INDEXER, name: "Renamed" });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const dialog = await openEdit(user, "My Indexer");
    const name = within(dialog).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "Renamed");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toMatchObject({ name: "Renamed" });
    expect(body).not.toHaveProperty("auth");
  });

  it("form_login edit: changing only the username does not blank the password", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [{ ...INDEXER, auth_kind: "form_login", has_secret: true }] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/indexers/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...INDEXER });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const dialog = await openEdit(user, "My Indexer");
    await user.type(within(dialog).getByLabelText("Username"), "alice2");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toMatchObject({ auth: { kind: "form_login", username: "alice2" } });
    expect((body as unknown as { auth: Record<string, unknown> }).auth).not.toHaveProperty(
      "password",
    );
  });

  it("form_login edit: changing only the password does not blank the username", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [{ ...INDEXER, auth_kind: "form_login", has_secret: true }] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/indexers/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...INDEXER });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const dialog = await openEdit(user, "My Indexer");
    await user.click(within(dialog).getByRole("button", { name: "Replace Password" }));
    await user.type(within(dialog).getByLabelText("Password"), "newpass");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    expect(body).toMatchObject({ auth: { kind: "form_login", password: "newpass" } });
    expect((body as unknown as { auth: Record<string, unknown> }).auth).not.toHaveProperty(
      "username",
    );
  });

  it("form_login edit: saving with no credential change sends no auth", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [{ ...INDEXER, auth_kind: "form_login", has_secret: true }] });
    let body: Record<string, unknown> | null = null;
    server.use(
      http.patch("/api/indexers/1", async ({ request }) => {
        body = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ ...INDEXER, name: "Renamed" });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const dialog = await openEdit(user, "My Indexer");
    const name = within(dialog).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "Renamed");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(body).not.toBeNull());
    // Both credential fields untouched → buildAuthUpdate no-ops, so no auth is
    // sent and the stored form_login credential is never rotated.
    expect(body).toMatchObject({ name: "Renamed" });
    expect(body).not.toHaveProperty("auth");
  });

  it("rejects a kind change to api_key with a blank key (no empty secret stored)", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [{ ...INDEXER, auth_kind: "none", has_secret: false }] });
    let patched = false;
    server.use(
      http.patch("/api/indexers/1", () => {
        patched = true;
        return HttpResponse.json({ ...INDEXER });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const dialog = await openEdit(user, "My Indexer");
    await user.click(within(dialog).getByRole("combobox", { name: "Sign-in" }));
    await user.click(await screen.findByRole("option", { name: "API key" }));
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    expect(await within(dialog).findByText("Required")).toBeInTheDocument();
    expect(patched).toBe(false);
  });

  it("draws each indexer as one row with its kind left out, Edit and a menu of Test, Disable, Delete", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [INDEXER] });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    expect(row("My Indexer")).toHaveTextContent("Healthy");
    expect(row("My Indexer")).not.toHaveTextContent("Newznab");
    expect(within(row("My Indexer")).queryByRole("button", { name: /^Test/ })).toBeNull();
    expect(
      within(row("My Indexer")).getByRole("button", { name: "Edit My Indexer" }),
    ).toBeVisible();
    await user.click(
      within(row("My Indexer")).getByRole("button", { name: "Actions for My Indexer" }),
    );
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Test", "Disable", "Delete"]);
  });

  it("opens an indexer's fields in place, closing the pane once its save lands", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([INDEXER]);

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const pane = await openEdit(user, "My Indexer");
    expect(within(pane).getByRole("button", { name: "Test" })).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
    const name = within(pane).getByLabelText("Name");
    await user.clear(name);
    await user.type(name, "Renamed");
    await user.click(within(pane).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(backend.patches).toHaveLength(1));
    await waitFor(() => expect(screen.queryByRole("group", { name: /^Edit/ })).toBeNull());
    expect(await screen.findByText("Renamed")).toBeInTheDocument();
  });

  it("asks before Close drops a dirty pane", async () => {
    const user = userEvent.setup();
    listAll({ indexers: [INDEXER] });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const pane = await openEdit(user, "My Indexer");
    await user.type(within(pane).getByLabelText("Name"), "!");
    await user.click(screen.getByRole("button", { name: "Close My Indexer" }));
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    expect(within(pane).getByLabelText("Name")).toHaveValue("My Indexer!");

    await user.click(screen.getByRole("button", { name: "Close My Indexer" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await waitFor(() =>
      expect(screen.queryByRole("group", { name: "Edit My Indexer" })).toBeNull(),
    );
  });

  it("puts slskd last in the one Indexers card, at its own soulseek anchor", async () => {
    listAll({
      indexers: [
        { ...INDEXER, id: 5, kind: "soulseek", name: "slskd", url: "http://127.0.0.1:5030" },
        INDEXER,
      ],
    });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("slskd");

    const indexers = screen.getByRole("region", { name: /^Indexers/ });
    expect(within(indexers).getByText("Where cider looks for releases.")).toBeInTheDocument();
    const soulseek = within(indexers).getByRole("region", { name: "Soulseek" });
    expect(soulseek).toHaveAttribute("id", "soulseek");
    expect(within(soulseek).getByText("slskd")).toBeInTheDocument();
    expect(row("slskd")).toHaveTextContent("Soulseek · 127.0.0.1:5030");
    const names = within(indexers)
      .getAllByText(/^(slskd|My Indexer)$/)
      .map((element) => element.textContent);
    expect(names).toEqual(["My Indexer", "slskd"]);
    expect(screen.getAllByRole("region", { name: "Soulseek" })).toHaveLength(1);
  });

  it.each([
    ["from lg", true],
    ["below lg", false],
  ])("opens slskd's pane on a link to #soulseek %s", async (_width, desktop) => {
    if (!desktop) {
      stubWidth(390);
    }
    listAll({
      indexers: [
        INDEXER,
        { ...INDEXER, id: 5, kind: "soulseek", name: "slskd", url: "http://127.0.0.1:5030" },
      ],
    });

    renderWithProviders(<IndexersGroup />, ["/admin/settings/sources#soulseek"]);

    expect(await screen.findByRole("group", { name: "Edit slskd" })).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Edit My Indexer" })).toBeNull();
  });

  it("keeps the indexers anchor and opens no pane on a link to #indexers", async () => {
    listAll({ indexers: [INDEXER] });

    renderWithProviders(<IndexersGroup />, ["/admin/settings/sources#indexers"]);
    await screen.findByText("My Indexer");

    expect(screen.getByRole("region", { name: /^Indexers/ })).toHaveAttribute("id", "indexers");
    expect(screen.queryByRole("group", { name: /^Edit/ })).toBeNull();
  });

  it("disables an indexer without a confirm, and Undo enables it again", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([INDEXER]);

    renderWithProviders(
      <>
        <IndexersGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Disable");

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await waitFor(() => expect(backend.patches).toEqual([{ enabled: false }]));
    expect(await within(row("My Indexer")).findByText("Disabled")).toBeInTheDocument();
    expect(await screen.findByText("My Indexer disabled")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(backend.patches).toEqual([{ enabled: false }, { enabled: true }]));
    await waitFor(() =>
      expect(within(row("My Indexer")).queryByText("Disabled")).not.toBeInTheDocument(),
    );
    // The Undo is the last word: it offers no Undo of its own.
    expect(screen.queryByText("My Indexer enabled")).not.toBeInTheDocument();
  });

  it("shows the server's message under the row when Undo fails", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([INDEXER]);

    renderWithProviders(
      <>
        <IndexersGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Disable");
    await screen.findByText("My Indexer disabled");
    server.use(
      http.patch("/api/indexers/:id", () => apiError(500, "internal", "database is locked")),
    );
    await user.click(screen.getByRole("button", { name: "Undo" }));

    expect(await within(row("My Indexer")).findByRole("alert")).toHaveTextContent(
      "database is locked",
    );
    expect(backend.rows[0]?.enabled).toBe(false);
    expect(within(row("My Indexer")).getByText("Disabled")).toBeInTheDocument();
  });

  it("enables a disabled indexer from its menu", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([{ ...INDEXER, enabled: false }]);

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("Disabled");

    await chooseRowAction(user, "My Indexer", "Enable");

    await waitFor(() => expect(backend.patches).toEqual([{ enabled: true }]));
    await waitFor(() => expect(screen.queryByText("Disabled")).not.toBeInTheDocument());
  });

  it("deletes an indexer only after the confirm, and the row goes", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([INDEXER]);

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Delete");
    const dialog = await screen.findByRole("dialog", { name: "Delete My Indexer?" });
    expect(backend.deletes).toEqual([]);

    await user.click(within(dialog).getByRole("button", { name: "Delete" }));

    await waitFor(() => expect(backend.deletes).toEqual([1]));
    expect(await screen.findByText("No indexers yet.")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add indexer" })).toHaveFocus();
  });

  it("returns focus to the row menu when the delete confirm is cancelled", async () => {
    const user = userEvent.setup();
    serveIndexers([INDEXER]);

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Delete");
    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Actions for My Indexer" })).toHaveFocus(),
    );
  });

  it("refreshes the list when a failed delete is closed", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([INDEXER]);
    server.use(
      http.delete("/api/indexers/:id", () => {
        backend.rows = [];
        return apiError(404, "not_found", "indexer 1 not found");
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Delete");
    const dialog = await screen.findByRole("dialog", { name: "Delete My Indexer?" });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("indexer 1 not found");
    await user.click(within(dialog).getByRole("button", { name: "Close" }));

    expect(await screen.findByText("No indexers yet.")).toBeInTheDocument();
  });

  it("shows the server's message under the row when disabling an indexer fails", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([INDEXER]);
    server.use(
      http.patch("/api/indexers/:id", () => apiError(500, "internal", "database is locked")),
    );

    renderWithProviders(
      <>
        <IndexersGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Disable");

    expect(await within(row("My Indexer")).findByRole("alert")).toHaveTextContent(
      "database is locked",
    );
    expect(backend.rows[0]?.enabled).toBe(true);
    expect(within(row("My Indexer")).queryByText("Disabled")).toBeNull();
  });

  it("shows a delete that fails after another confirm has replaced its dialog under its row", async () => {
    const user = userEvent.setup();
    serveIndexers([INDEXER, { ...INDEXER, id: 2, name: "Backup Indexer" }]);
    const firstDelete = gate<void>();
    server.use(
      http.delete("/api/indexers/1", async () => {
        await firstDelete.wait;
        return apiError(500, "internal", "database is locked");
      }),
    );

    renderWithProviders(
      <>
        <IndexersGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Delete");
    const dialog = await screen.findByRole("dialog", { name: "Delete My Indexer?" });
    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    // The modal keeps a user off the rows behind it, so open the second
    // confirm past it the way another caller could.
    fireEvent.keyDown(
      screen.getByRole("button", { name: "Actions for Backup Indexer", hidden: true }),
      { key: "Enter" },
    );
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete", hidden: true }));
    await screen.findByRole("dialog", { name: "Delete Backup Indexer?" });

    firstDelete.open();

    expect(await within(row("My Indexer")).findByRole("alert", { hidden: true })).toHaveTextContent(
      "database is locked",
    );
  });

  it("cancelling the delete confirm sends nothing", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([INDEXER]);

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Delete");
    await user.click(await screen.findByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(backend.deletes).toEqual([]);
    expect(screen.getByText("My Indexer")).toBeInTheDocument();
  });

  it("holds the row's Test while the probe runs, and toasts a pass", async () => {
    const user = userEvent.setup();
    serveIndexers([sittingOut("unreachable", { id: 1, name: "My Indexer" })]);
    const probe = gate<void>();
    server.use(
      http.post("/api/indexers/1/test", async () => {
        await probe.wait;
        return HttpResponse.json({ status: "healthy" });
      }),
    );

    renderWithProviders(
      <>
        <IndexersGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("My Indexer");

    await user.click(screen.getByRole("button", { name: "Test My Indexer" }));
    expect(screen.getByRole("button", { name: "Test My Indexer" })).toHaveTextContent("Testing…");

    probe.open();
    expect(
      await screen.findByText("My Indexer answered and is back in searches"),
    ).toBeInTheDocument();
  });

  it.each([
    [
      "a probe its site rate limits",
      () => HttpResponse.json({ status: "rate_limited", detail: "indexer rate limited" }),
      "My Indexer is slowed down by the site",
    ],
    [
      "an unhealthy probe",
      () => HttpResponse.json({ status: "unhealthy", detail: "connection refused" }),
      "My Indexer failed the test: connection refused",
    ],
    [
      "a server error",
      () => apiError(500, "internal", "probe crashed"),
      "My Indexer failed the test: probe crashed",
    ],
    [
      "a network failure",
      () => HttpResponse.error(),
      "My Indexer failed the test: The test could not reach cider.",
    ],
  ])("shows the outcome of %s under the row, no toast", async (_case, respond, message) => {
    const user = userEvent.setup();
    serveIndexers([INDEXER]);
    server.use(http.post("/api/indexers/1/test", respond));

    renderWithProviders(
      <>
        <IndexersGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("My Indexer");

    await chooseRowAction(user, "My Indexer", "Test");

    expect(await within(row("My Indexer")).findByText(message)).toBeInTheDocument();
    expect(document.querySelector("[data-sonner-toast]")).toBeNull();
  });

  it("refreshes the health pill after a row Test", async () => {
    const user = userEvent.setup();
    const backend = serveIndexers([{ ...INDEXER, health: null }]);
    server.use(
      http.post("/api/indexers/1/test", () => {
        backend.rows = backend.rows.map((row) => ({ ...row, health: "healthy" }));
        return HttpResponse.json({ status: "healthy" });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("Unknown");

    await chooseRowAction(user, "My Indexer", "Test");

    expect(await screen.findByText("Healthy")).toBeInTheDocument();
  });

  it("returns focus to Edit when the pane closes from its Cancel", async () => {
    const user = userEvent.setup();
    serveIndexers([INDEXER]);

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const pane = await openEdit(user, "My Indexer");
    await user.click(within(pane).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("group", { name: /^Edit/ })).toBeNull());
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Edit My Indexer" })).toHaveFocus(),
    );
  });

  it("returns focus to Add indexer when a new indexer's pane closes", async () => {
    const user = userEvent.setup();
    listAll();

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("No indexers yet.");
    const pane = await openNew(user);
    await user.click(within(pane).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("group", { name: "New indexer" })).toBeNull());
    await waitFor(() => expect(screen.getByRole("button", { name: "Add indexer" })).toHaveFocus());
  });

  it("returns focus to Edit when a dirty edit is discarded", async () => {
    const user = userEvent.setup();
    serveIndexers([INDEXER]);

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("My Indexer");

    const pane = await openEdit(user, "My Indexer");
    await user.type(within(pane).getByLabelText("Name"), " renamed");
    await user.click(within(pane).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    await waitFor(() => expect(screen.queryByRole("group", { name: /^Edit/ })).toBeNull());
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Edit My Indexer" })).toHaveFocus(),
    );
  });
});

describe("IndexersGroup as R5-02 draws it", () => {
  // The rows' "Last search 12 min ago" is read at render; a clock still running then could
  // read a minute more on a slow run.
  const now = new Date(2026, 10, 17, 18, 0);
  const mockup = makeSettingsMockup(now);
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["Date"], now });
    server.use(http.get("/api/download-clients", () => HttpResponse.json([])));
  });

  it("lists every indexer, slskd last, the benched one with its reason and since when", async () => {
    stubDesktop();
    listAll({ indexers: mockup.indexers });

    renderWithProviders(<IndexersGroup />);
    await screen.findByText("RuTracker");

    expect(screen.getByRole("heading", { name: "Indexers 4" })).toBeInTheDocument();
    expect(within(row("slskd")).getByText(/^Soulseek · /)).toBeInTheDocument();
    const benched = row("RuTracker");
    expect(within(benched).getByText("Benched")).toBeInTheDocument();
    expect(
      within(benched).getByText(
        "Benched after 3 timeouts in a row; cider searches it again at 17:20, or a test search readmits it now",
      ),
    ).toHaveClass("text-status-failed");
    expect(within(benched).getByText("Since 09:40 · 5 imported")).toBeInTheDocument();
    expect(
      within(row("The Pirate Bay")).getByText("186 imported · about 24 s a search"),
    ).toBeVisible();
    expect(within(row("Internet Archive")).getByText("Last search 12 min ago")).toBeVisible();
  });

  it("makes the benched row's Test the page's one filled button, and confirms the readmission", async () => {
    stubDesktop();
    const user = userEvent.setup();
    listAll({ indexers: mockup.indexers });
    server.use(http.post("/api/indexers/1/test", () => HttpResponse.json({ status: "healthy" })));

    renderWithProviders(
      <>
        <IndexersGroup />
        <Toaster />
      </>,
    );
    await screen.findByText("RuTracker");

    const filled = screen
      .getAllByRole("button")
      .filter((button) => button.getAttribute("data-variant") === "default");
    expect(filled.map((button) => button.getAttribute("aria-label"))).toEqual([
      "Test search RuTracker",
    ]);

    await user.click(screen.getByRole("button", { name: "Test search RuTracker" }));
    expect(await screen.findByText("RuTracker answered and is back in searches")).toBeVisible();
  });

  it("gives the phone's benched row a full-width Test search, the other rows opening in place", async () => {
    const user = userEvent.setup();
    listAll({ indexers: mockup.indexers });
    let probed = false;
    server.use(
      http.post("/api/indexers/1/test", () => {
        probed = true;
        return HttpResponse.json({ status: "healthy" });
      }),
    );

    renderWithProviders(<IndexersGroup />);
    await user.click(await screen.findByRole("button", { name: "Test search RuTracker" }));
    await waitFor(() => expect(probed).toBe(true));

    const pirate = screen.getByRole("button", { name: /^The Pirate Bay/ });
    expect(pirate).toHaveTextContent("Healthy · 186 imported");
    await user.click(pirate);
    const pane = await screen.findByRole("group", { name: "Edit The Pirate Bay" });
    expect(within(pane).getByRole("button", { name: "Test" })).toHaveClass("w-full");
    await user.click(screen.getByRole("button", { name: "Actions for The Pirate Bay" }));
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Disable", "Delete"]);
  });
});

describe("IndexersGroup deleting the indexer its pane holds", () => {
  it("closes the pane and leaves no unsaved edits once the open indexer is deleted", async () => {
    stubWidth(390);
    const user = userEvent.setup();
    const backend = serveIndexers([INDEXER, { ...INDEXER, id: 2, name: "Other" }]);
    server.use(http.get("/api/download-clients", () => HttpResponse.json([])));

    renderWithProviders(
      <>
        <IndexersGroup />
        <DirtyProbe />
      </>,
    );
    await user.click(await screen.findByRole("button", { name: /^My Indexer/ }));
    const pane = await screen.findByRole("group", { name: "Edit My Indexer" });
    await user.type(within(pane).getByRole("textbox", { name: "Name" }), " renamed");
    expect(screen.getByText("Unsaved: sources.indexers")).toBeInTheDocument();

    await chooseRowAction(user, "My Indexer", "Delete");
    await user.click(await screen.findByRole("button", { name: "Delete" }));

    await waitFor(() => expect(backend.deletes).toEqual([1]));
    await waitFor(() => expect(screen.queryByText("My Indexer")).toBeNull());
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Edit My Indexer" })).toBeNull();
  });
});
