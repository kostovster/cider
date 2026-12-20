import { beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";

import type { UserView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import {
  apiError,
  makeApiKeyView,
  makeHomeView,
  makeIdentity,
  makeUserView,
} from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { DirtyProbe } from "@/test/dirty-probe";
import { UserPage } from "@/routes/admin/settings/groups/UsersGroup";
import { SettingsLayout } from "@/routes/admin/settings/SettingsLayout";
import { UsersAccess } from "@/routes/admin/settings/sections/UsersAccess";

function renderUsers() {
  server.use(http.get("/api/home", () => HttpResponse.json(makeHomeView())));
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/admin/settings" element={<SettingsLayout />}>
          <Route path="access" element={<UsersAccess />} />
        </Route>
      </Routes>
      <Toaster />
      <DirtyProbe />
    </>,
    ["/admin/settings/access"],
  );
}

function serveUsers(users: UserView[]) {
  server.use(http.get("/api/users", () => HttpResponse.json(users)));
}

async function rowFor(username: string): Promise<HTMLElement> {
  const row = (await screen.findByText(username)).closest('[data-testid="user-row"]');
  if (!(row instanceof HTMLElement)) {
    throw new Error(`expected a user row for ${username}`);
  }
  return row;
}

async function openPane(user: UserEvent, username: string): Promise<HTMLElement> {
  await user.click(await screen.findByRole("button", { name: `Edit ${username}` }));
  return screen.getByRole("group", { name: `Edit ${username}` });
}

async function openNewUser(user: UserEvent): Promise<HTMLElement> {
  await user.click(await screen.findByRole("button", { name: "Add user" }));
  return screen.getByRole("group", { name: "New user" });
}

async function newKeyDialog(user: UserEvent, username: string): Promise<HTMLElement> {
  const pane = await openPane(user, username);
  await user.click(within(pane).getByRole("button", { name: "New API key" }));
  return screen.findByRole("dialog", { name: `API key for ${username}` });
}

async function deleteFromPane(user: UserEvent, username: string): Promise<void> {
  const pane = await openPane(user, username);
  await user.click(within(pane).getByRole("button", { name: "Delete user" }));
}

function held(): { gate: Promise<void>; release: () => void } {
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { gate, release };
}

function serveOwnedKeys(names: string[]) {
  const backend = {
    keys: names.map((name, index) => makeApiKeyView({ id: index + 3, name })),
  };
  const account = () =>
    makeUserView({
      id: 1,
      username: "operator",
      role: "admin",
      api_key_count: backend.keys.length,
    });
  server.use(
    http.get("/api/users", () => HttpResponse.json([account()])),
    http.get("/api/users/1/keys", () => HttpResponse.json(backend.keys)),
    http.delete("/api/users/1/keys/:keyId", ({ params }) => {
      backend.keys = backend.keys.filter((key) => String(key.id) !== params.keyId);
      return new HttpResponse(null, { status: 204 });
    }),
  );
}

async function revokeFromPane(user: UserEvent, keyName: string): Promise<HTMLElement> {
  const pane = await openPane(user, "operator");
  await user.click(await within(pane).findByRole("button", { name: `Revoke ${keyName}` }));
  await user.click(await screen.findByRole("button", { name: "Revoke key" }));
  return pane;
}

function serveMe(id = 1) {
  server.use(
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ id, username: "operator" }))),
  );
}

describe("Users management", () => {
  beforeEach(() => {
    stubDesktop();
    serveMe();
  });

  it("lists one row per account with its role and keys, and no row menu", async () => {
    serveUsers([
      makeUserView({ id: 1, username: "operator", role: "admin" }),
      makeUserView({
        id: 2,
        username: "apikey-admin",
        role: "admin",
        api_key_count: 1,
        service_account: true,
      }),
      makeUserView({ id: 7, username: "lily", role: "user", auto_approve: true }),
    ]);

    renderUsers();

    const users = await screen.findByRole("region", { name: "Users" });
    expect(
      within(users).getByText("Who signs in, and whose requests skip your approval."),
    ).toBeInTheDocument();
    expect(screen.queryByRole("table")).toBeNull();
    const operator = await rowFor("operator");
    expect(operator).toHaveTextContent("operator You");
    expect(operator).toHaveTextContent("Admin");
    const service = await rowFor("apikey-admin");
    expect(service).toHaveTextContent("Service account · 1 API key");
    expect(within(service).queryByRole("switch")).toBeNull();
    const lily = await rowFor("lily");
    expect(lily).toHaveTextContent("Household");
    expect(lily).not.toHaveTextContent("You");
    expect(
      within(lily).getByRole("switch", { name: "Auto-approve requests from lily" }),
    ).toBeChecked();
    for (const row of [operator, service, lily]) {
      expect(within(row).queryByRole("button", { name: /^Actions for/ })).toBeNull();
      expect(within(row).getAllByRole("button")).toHaveLength(1);
    }
  });

  it("shows a retryable error when the list fails to load", async () => {
    let failing = true;
    server.use(
      http.get("/api/users", () =>
        failing
          ? apiError(500, "internal", "database is locked")
          : HttpResponse.json([makeUserView({ id: 1, username: "operator", role: "admin" })]),
      ),
    );
    const user = userEvent.setup();

    renderUsers();

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Couldn't load users");
    expect(alert).toHaveTextContent("database is locked");

    failing = false;
    await user.click(within(alert).getByRole("button", { name: "Retry" }));

    expect(await screen.findByText("operator")).toBeInTheDocument();
  });

  it("creates a user with the chosen role in a pane at the card's foot", async () => {
    let body: unknown = null;
    server.use(
      http.get("/api/users", () =>
        HttpResponse.json([makeUserView({ id: 1, username: "operator", role: "admin" })]),
      ),
      http.post("/api/users", async ({ request }) => {
        body = await request.json();
        return HttpResponse.json(makeUserView({ id: 9, username: "sam", role: "admin" }), {
          status: 201,
        });
      }),
    );
    const user = userEvent.setup();

    renderUsers();
    await rowFor("operator");

    const pane = await openNewUser(user);
    await user.type(within(pane).getByLabelText("Username"), "sam");
    await user.type(within(pane).getByLabelText("Password"), "pw-123456");
    await user.click(within(pane).getByRole("radio", { name: "Admin" }));
    await user.click(within(pane).getByRole("button", { name: "Create user" }));

    await waitFor(() =>
      expect(body).toEqual({ username: "sam", password: "pw-123456", role: "admin" }),
    );
    await waitFor(() => expect(screen.queryByRole("group", { name: "New user" })).toBeNull());
  });

  it("requires a username and a password before creating", async () => {
    let posts = 0;
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(
      http.post("/api/users", () => {
        posts += 1;
        return HttpResponse.json(makeUserView(), { status: 201 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();
    await rowFor("operator");

    const pane = await openNewUser(user);
    await user.click(within(pane).getByRole("button", { name: "Create user" }));

    expect(await within(pane).findByText("Enter a username")).toBeInTheDocument();
    expect(within(pane).getByText("Enter a password")).toBeInTheDocument();
    expect(posts).toBe(0);
  });

  it("asks before Cancel discards a dirty pane, and guards the route while dirty", async () => {
    serveUsers([makeUserView({ id: 7, username: "lily", role: "user" })]);
    const user = userEvent.setup();

    renderUsers();

    const pane = await openPane(user, "lily");
    await user.type(within(pane).getByLabelText("New password"), "secret");

    await user.click(within(pane).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));
    expect(within(pane).getByLabelText("New password")).toHaveValue("secret");

    await user.click(screen.getByRole("button", { name: "Close lily" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await waitFor(() => expect(screen.queryByRole("group", { name: "Edit lily" })).toBeNull());
  });

  it("shows a failed save inside the pane and keeps it open", async () => {
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(http.post("/api/users", () => apiError(409, "conflict", "username taken")));
    const user = userEvent.setup();

    renderUsers();
    await rowFor("operator");

    const pane = await openNewUser(user);
    await user.type(within(pane).getByLabelText("Username"), "sam");
    await user.type(within(pane).getByLabelText("Password"), "pw-123456");
    await user.click(within(pane).getByRole("button", { name: "Create user" }));

    expect(await within(pane).findByRole("alert")).toHaveTextContent("username taken");
    expect(within(pane).getByLabelText("Username")).toHaveValue("sam");
  });

  it("shows a refused demotion's sentence naming the keys inside the pane", async () => {
    const refusal = "revoke the account's API keys before demoting it: 'automation' (ck_abc)";
    let patched: unknown = null;
    serveUsers([
      makeUserView({ id: 1, username: "operator", role: "admin" }),
      makeUserView({ id: 2, username: "ops", role: "admin", api_key_count: 1 }),
    ]);
    server.use(
      http.get("/api/users/2/keys", () =>
        HttpResponse.json([makeApiKeyView({ id: 3, name: "automation", prefix: "ck_abc" })]),
      ),
      http.patch("/api/users/2", async ({ request }) => {
        patched = await request.json();
        return apiError(409, "conflict", refusal);
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    const pane = await openPane(user, "ops");
    await user.click(within(pane).getByRole("radio", { name: "Household" }));
    await user.click(within(pane).getByRole("button", { name: "Save changes" }));

    expect(await within(pane).findByRole("alert")).toHaveTextContent(refusal);
    expect(patched).toEqual({ username: "ops", role: "user" });
    expect(within(pane).getByRole("radio", { name: "Household" })).toBeChecked();
  });

  it("edits a user in place and keeps the password when the field is left blank", async () => {
    let patched: unknown = null;
    serveUsers([makeUserView({ id: 7, username: "lily", role: "user" })]);
    server.use(
      http.patch("/api/users/7", async ({ request }) => {
        patched = await request.json();
        return HttpResponse.json(makeUserView({ id: 7, username: "lily2", role: "user" }));
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    const pane = await openPane(user, "lily");
    expect(within(pane).getByLabelText("New password")).toHaveAttribute(
      "placeholder",
      "Leave blank to keep it",
    );
    expect(within(pane).getByText("Household uses the request portal only.")).toBeInTheDocument();
    const username = within(pane).getByLabelText("Username");
    expect(username).toHaveValue("lily");
    await user.clear(username);
    await user.type(username, "lily2");
    await user.click(within(pane).getByRole("button", { name: "Save changes" }));

    await waitFor(() => expect(patched).toEqual({ username: "lily2", role: "user" }));
    await waitFor(() => expect(screen.queryByRole("group", { name: "Edit lily" })).toBeNull());
  });

  it("opens one account at a time, asking before another drops unsaved edits", async () => {
    serveUsers([
      makeUserView({ id: 7, username: "lily", role: "user" }),
      makeUserView({ id: 8, username: "kim", role: "user" }),
    ]);
    const user = userEvent.setup();

    renderUsers();

    const lily = await openPane(user, "lily");
    await user.type(within(lily).getByLabelText("New password"), "secret");
    await user.click(screen.getByRole("button", { name: "Edit kim" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    expect(await screen.findByRole("group", { name: "Edit kim" })).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Edit lily" })).toBeNull();
  });

  it("puts a household account's Auto-approve in its pane, and no API keys", async () => {
    serveUsers([makeUserView({ id: 7, username: "lily", role: "user", auto_approve: true })]);
    const user = userEvent.setup();

    renderUsers();

    const pane = await openPane(user, "lily");
    expect(within(pane).getByRole("switch", { name: "Auto-approve requests" })).toBeChecked();
    expect(
      screen.getAllByRole("switch"),
      "the row's inline Auto-approve gives way to the pane's while it is open",
    ).toHaveLength(1);
    expect(within(pane).queryByRole("button", { name: "New API key" })).toBeNull();
    expect(within(pane).getByRole("button", { name: "Delete user" })).toBeInTheDocument();
  });

  it("shows a service account's role as never signing in, with no password field", async () => {
    serveUsers([
      makeUserView({
        id: 2,
        username: "apikey-admin",
        role: "admin",
        api_key_count: 1,
        service_account: true,
      }),
    ]);
    server.use(
      http.get("/api/users/2/keys", () =>
        HttpResponse.json([makeApiKeyView({ id: 3, name: "ciderd-cli" })]),
      ),
    );
    const user = userEvent.setup();

    renderUsers();

    const pane = await openPane(user, "apikey-admin");
    expect(within(pane).getByText("Service account · never signs in")).toBeInTheDocument();
    expect(within(pane).queryByLabelText("New password")).toBeNull();
    expect(within(pane).queryByRole("radiogroup", { name: "Role" })).toBeNull();
    expect(
      await within(pane).findByRole("list", { name: "API keys for apikey-admin" }),
    ).toHaveTextContent("ciderd-cli");
    expect(within(pane).getByRole("button", { name: "New API key" })).toBeInTheDocument();
  });

  it("toggles auto-approve with a PATCH of only that field and no GET first", async () => {
    const backend = { user: makeUserView({ id: 7, username: "lily", auto_approve: false }) };
    const log: string[] = [];
    const patches: unknown[] = [];
    server.use(
      http.get("/api/users", () => {
        log.push("GET");
        return HttpResponse.json([backend.user]);
      }),
      http.patch("/api/users/7", async ({ request }) => {
        log.push("PATCH");
        const body = (await request.json()) as { auto_approve: boolean };
        patches.push(body);
        backend.user = { ...backend.user, auto_approve: body.auto_approve };
        return HttpResponse.json(backend.user);
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    const toggle = await screen.findByRole("switch", {
      name: "Auto-approve requests from lily",
    });
    await waitFor(() => expect(toggle).toBeEnabled());
    log.length = 0;

    await user.click(toggle);

    await waitFor(() => expect(patches).toEqual([{ auto_approve: true }]));
    expect(log[0]).toBe("PATCH");
    await waitFor(() => expect(toggle).toHaveAttribute("aria-checked", "true"));
  });

  it("undoes an auto-approve change from its toast", async () => {
    const backend = { user: makeUserView({ id: 7, username: "lily", auto_approve: false }) };
    const patches: unknown[] = [];
    server.use(
      http.get("/api/users", () => HttpResponse.json([backend.user])),
      http.patch("/api/users/7", async ({ request }) => {
        const body = (await request.json()) as { auto_approve: boolean };
        patches.push(body);
        backend.user = { ...backend.user, auto_approve: body.auto_approve };
        return HttpResponse.json(backend.user);
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    const toggle = await screen.findByRole("switch", {
      name: "Auto-approve requests from lily",
    });
    await waitFor(() => expect(toggle).toBeEnabled());
    await user.click(toggle);
    await user.click(await screen.findByRole("button", { name: "Undo" }));

    await waitFor(() => expect(patches).toEqual([{ auto_approve: true }, { auto_approve: false }]));
    await waitFor(() => expect(toggle).toHaveAttribute("aria-checked", "false"));
  });

  it("requires a key name before minting an API key", async () => {
    let posts = 0;
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(
      http.post("/api/users/1/keys", () => {
        posts += 1;
        return HttpResponse.json({}, { status: 201 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    const dialog = await newKeyDialog(user, "operator");
    await user.click(within(dialog).getByRole("button", { name: "Create key" }));

    expect(await within(dialog).findByText("Enter a key name")).toBeInTheDocument();
    expect(posts).toBe(0);
  });

  it("reveals a minted API key once, and only I've saved it closes the dialog", async () => {
    let body: unknown = null;
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(
      http.post("/api/users/1/keys", async ({ request }) => {
        body = await request.json();
        return HttpResponse.json(
          { id: 3, name: "automation", prefix: "ck_abc", key: "ck_abc.PLAINTEXT-ONCE" },
          { status: 201 },
        );
      }),
    );
    // The modal sets pointer-events: none outside its content.
    const user = userEvent.setup({ pointerEventsCheck: 0 });

    renderUsers();

    const dialog = await newKeyDialog(user, "operator");
    await user.type(within(dialog).getByLabelText("Key name"), "automation");
    await user.click(within(dialog).getByRole("button", { name: "Create key" }));

    expect(await within(dialog).findByText(/ck_abc\.PLAINTEXT-ONCE/)).toBeInTheDocument();
    expect(body).toEqual({ name: "automation" });
    expect(within(dialog).queryByRole("button", { name: "Close" })).not.toBeInTheDocument();

    await user.keyboard("{Escape}");
    expect(screen.getByRole("dialog", { name: "API key for operator" })).toBeInTheDocument();

    const overlay = document.querySelector<HTMLElement>('[data-slot="dialog-overlay"]');
    if (overlay === null) {
      throw new Error("expected the dialog overlay");
    }
    await user.click(overlay);
    expect(screen.getByRole("dialog", { name: "API key for operator" })).toBeInTheDocument();
    expect(within(dialog).getByText(/ck_abc\.PLAINTEXT-ONCE/)).toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "I've saved it" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.queryByText(/ck_abc\.PLAINTEXT-ONCE/)).not.toBeInTheDocument();
  });

  it("shows a failed key mint inside the dialog", async () => {
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(
      http.post("/api/users/1/keys", () => apiError(500, "internal", "key store unavailable")),
    );
    const user = userEvent.setup();

    renderUsers();

    const dialog = await newKeyDialog(user, "operator");
    await user.type(within(dialog).getByLabelText("Key name"), "automation");
    await user.click(within(dialog).getByRole("button", { name: "Create key" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("key store unavailable");
    expect(within(dialog).getByRole("button", { name: "Cancel" })).toBeEnabled();
  });

  it("keeps the key dialog open while the key is being minted, then reveals it", async () => {
    const { gate: minted, release: mint } = held();
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(
      http.post("/api/users/1/keys", async () => {
        await minted;
        return HttpResponse.json(
          { id: 3, name: "automation", prefix: "ck_abc", key: "ck_abc.PLAINTEXT-ONCE" },
          { status: 201 },
        );
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    const dialog = await newKeyDialog(user, "operator");
    await user.type(within(dialog).getByLabelText("Key name"), "automation");
    await user.click(within(dialog).getByRole("button", { name: "Create key" }));

    await waitFor(() =>
      expect(within(dialog).getByRole("button", { name: "Cancel" })).toBeDisabled(),
    );
    await user.keyboard("{Escape}");
    expect(screen.getByRole("dialog", { name: "API key for operator" })).toBeInTheDocument();

    mint();
    expect(await within(dialog).findByText(/ck_abc\.PLAINTEXT-ONCE/)).toBeInTheDocument();
  });

  it("keeps a dirty pane open, its Cancel locked, while it saves", async () => {
    const { gate: saved, release: save } = held();
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(
      http.post("/api/users", async () => {
        await saved;
        return HttpResponse.json(makeUserView({ id: 9, username: "sam" }), { status: 201 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();
    await rowFor("operator");

    const pane = await openNewUser(user);
    await user.type(within(pane).getByLabelText("Username"), "sam");
    await user.type(within(pane).getByLabelText("Password"), "pw-123456");
    await user.click(within(pane).getByRole("button", { name: "Create user" }));

    await waitFor(() =>
      expect(within(pane).getByRole("button", { name: "Cancel" })).toBeDisabled(),
    );
    expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument();

    save();
    await waitFor(() => expect(screen.queryByRole("group", { name: "New user" })).toBeNull());
  });

  it("closes a deleted account's dirty pane, keeping the other account and no unsaved edits", async () => {
    const lily = makeUserView({ id: 7, username: "lily", role: "user" });
    const sam = makeUserView({ id: 8, username: "sam", role: "user" });
    const backend = { users: [lily, sam] };
    server.use(
      http.get("/api/users", () => HttpResponse.json(backend.users)),
      http.delete("/api/users/7", () => {
        backend.users = [sam];
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    const pane = await openPane(user, "lily");
    await user.type(within(pane).getByRole("textbox", { name: "Username" }), "-renamed");
    expect(screen.getByText("Unsaved: access.users")).toBeInTheDocument();
    await user.click(within(pane).getByRole("button", { name: "Delete user" }));
    await user.click(
      within(await screen.findByRole("dialog", { name: "Delete user “lily”?" })).getByRole(
        "button",
        { name: "Delete user" },
      ),
    );

    await waitFor(() => expect(screen.queryByRole("group", { name: "Edit lily" })).toBeNull());
    expect(screen.queryByRole("button", { name: "Edit lily" })).toBeNull();
    expect(screen.getByRole("button", { name: "Edit sam" })).toBeInTheDocument();
    expect(screen.getByText("Unsaved: none")).toBeInTheDocument();
  });

  it("confirms before deleting a user from the pane", async () => {
    const backend = { users: [makeUserView({ id: 7, username: "lily", role: "user" })] };
    const deletes: Array<string | null> = [];
    server.use(
      http.get("/api/users", () => HttpResponse.json(backend.users)),
      http.delete("/api/users/7", ({ request }) => {
        deletes.push(new URL(request.url).searchParams.get("revoke_keys"));
        backend.users = [];
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    await deleteFromPane(user, "lily");
    const confirm = await screen.findByRole("dialog", { name: "Delete user “lily”?" });
    await user.click(within(confirm).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(deletes).toEqual([]);

    await user.click(
      within(screen.getByRole("group", { name: "Edit lily" })).getByRole("button", {
        name: "Delete user",
      }),
    );
    await user.click(
      within(await screen.findByRole("dialog", { name: "Delete user “lily”?" })).getByRole(
        "button",
        { name: "Delete user" },
      ),
    );

    await waitFor(() => expect(deletes).toEqual([null]));
    expect(await screen.findByText("No accounts yet.")).toBeInTheDocument();
  });

  it("names the owned key count up front and cascades once the server confirms it", async () => {
    const revokeFlags: Array<string | null> = [];
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin", api_key_count: 2 })]);
    server.use(
      http.get("/api/users/1/keys", () => HttpResponse.json([])),
      http.delete("/api/users/1", ({ request }) => {
        const revoke = new URL(request.url).searchParams.get("revoke_keys");
        revokeFlags.push(revoke);
        return revoke === "true"
          ? new HttpResponse(null, { status: 204 })
          : apiError(409, "conflict", "user owns 2 API key(s)", { api_key_count: 2 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    await deleteFromPane(user, "operator");
    const confirm = await screen.findByRole("dialog", {
      name: "Delete user “operator” and revoke 2 API keys?",
    });
    await user.click(within(confirm).getByRole("button", { name: "Delete and revoke keys" }));

    await waitFor(() => expect(revokeFlags).toEqual([null, "true"]));
    expect(await screen.findByText("Deleted operator")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("names the server's key count again when keys were minted after the list loaded", async () => {
    const revokeFlags: Array<string | null> = [];
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin", api_key_count: 2 })]);
    server.use(
      http.get("/api/users/1/keys", () => HttpResponse.json([])),
      http.delete("/api/users/1", ({ request }) => {
        const revoke = new URL(request.url).searchParams.get("revoke_keys");
        revokeFlags.push(revoke);
        return revoke === "true"
          ? new HttpResponse(null, { status: 204 })
          : apiError(409, "conflict", "user owns 3 API key(s)", { api_key_count: 3 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    await deleteFromPane(user, "operator");
    await user.click(await screen.findByRole("button", { name: "Delete and revoke keys" }));

    const recount = await screen.findByRole("dialog", {
      name: "Delete user “operator” and revoke 3 API keys?",
    });
    expect(revokeFlags).toEqual([null]);
    await user.click(within(recount).getByRole("button", { name: "Delete and revoke keys" }));

    await waitFor(() => expect(revokeFlags).toEqual([null, "true"]));
  });

  it("shows a conflict that carries no key count instead of revoking keys", async () => {
    const revokeFlags: Array<string | null> = [];
    serveUsers([makeUserView({ id: 7, username: "lily", role: "user", api_key_count: 0 })]);
    server.use(
      http.delete("/api/users/7", ({ request }) => {
        revokeFlags.push(new URL(request.url).searchParams.get("revoke_keys"));
        return apiError(409, "conflict", "constraint failed");
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    await deleteFromPane(user, "lily");
    await user.click(
      within(await screen.findByRole("dialog", { name: "Delete user “lily”?" })).getByRole(
        "button",
        { name: "Delete user" },
      ),
    );

    expect(await within(await rowFor("lily")).findByRole("alert")).toHaveTextContent(
      "constraint failed",
    );
    expect(revokeFlags).toEqual([null]);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("lists an account's API keys in its pane, read only once the pane opens", async () => {
    let keyLists = 0;
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin", api_key_count: 2 })]);
    server.use(
      http.get("/api/users/1/keys", () => {
        keyLists += 1;
        return HttpResponse.json([
          makeApiKeyView({ id: 3, name: "home-assistant" }),
          makeApiKeyView({ id: 4, name: "backup" }),
        ]);
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    expect(await rowFor("operator")).toHaveTextContent("Admin · 2 API keys");
    expect(keyLists).toBe(0);

    const pane = await openPane(user, "operator");

    const keys = await within(pane).findByRole("list", { name: "API keys for operator" });
    expect(within(keys).getAllByRole("listitem")).toHaveLength(2);
  });

  it("says None beside New API key for an admin without keys", async () => {
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin", api_key_count: 0 })]);
    const user = userEvent.setup();

    renderUsers();

    const pane = await openPane(user, "operator");
    expect(within(pane).getByText("None")).toBeInTheDocument();
    expect(within(pane).getByRole("button", { name: "New API key" })).toBeInTheDocument();
  });

  it("refreshes the key count once a key is minted", async () => {
    const backend = {
      users: [makeUserView({ id: 1, username: "operator", role: "admin", api_key_count: 0 })],
    };
    server.use(
      http.get("/api/users", () => HttpResponse.json(backend.users)),
      http.get("/api/users/1/keys", () => HttpResponse.json([])),
      http.post("/api/users/1/keys", () => {
        backend.users = backend.users.map((account) => ({ ...account, api_key_count: 1 }));
        return HttpResponse.json(
          { id: 3, name: "automation", prefix: "ck_abc", key: "ck_abc.PLAINTEXT-ONCE" },
          { status: 201 },
        );
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    const dialog = await newKeyDialog(user, "operator");
    await user.type(within(dialog).getByLabelText("Key name"), "automation");
    await user.click(within(dialog).getByRole("button", { name: "Create key" }));
    await user.click(await within(dialog).findByRole("button", { name: "I've saved it" }));

    await waitFor(async () =>
      expect(await rowFor("operator")).toHaveTextContent("Admin · 1 API key"),
    );
  });

  it("refreshes the key count after a revoke and focuses New API key", async () => {
    serveOwnedKeys(["home-assistant", "backup"]);
    const user = userEvent.setup();

    renderUsers();

    const pane = await revokeFromPane(user, "home-assistant");

    await waitFor(async () =>
      expect(await rowFor("operator")).toHaveTextContent("Admin · 1 API key"),
    );
    await waitFor(() =>
      expect(within(pane).getByRole("button", { name: "New API key" })).toHaveFocus(),
    );
    expect(screen.getByText("backup")).toBeInTheDocument();
  });

  it("confirms the key cascade on a 409 then re-deletes with revoke_keys=true", async () => {
    const revokeFlags: Array<string | null> = [];
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(
      http.delete("/api/users/1", ({ request }) => {
        const revoke = new URL(request.url).searchParams.get("revoke_keys");
        revokeFlags.push(revoke);
        if (revoke === "true") {
          return new HttpResponse(null, { status: 204 });
        }
        return apiError(409, "conflict", "user owns 3 API key(s)", { api_key_count: 3 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    await deleteFromPane(user, "operator");
    await user.click(
      within(await screen.findByRole("dialog", { name: "Delete user “operator”?" })).getByRole(
        "button",
        { name: "Delete user" },
      ),
    );

    const cascade = await screen.findByRole("dialog", {
      name: "Delete user “operator” and revoke 3 API keys?",
    });
    expect(revokeFlags).toEqual([null]);
    await user.click(within(cascade).getByRole("button", { name: "Delete and revoke keys" }));

    await waitFor(() => expect(revokeFlags).toEqual([null, "true"]));
  });

  it("sends no second DELETE when the key cascade is cancelled", async () => {
    const revokeFlags: Array<string | null> = [];
    serveUsers([makeUserView({ id: 1, username: "operator", role: "admin" })]);
    server.use(
      http.delete("/api/users/1", ({ request }) => {
        revokeFlags.push(new URL(request.url).searchParams.get("revoke_keys"));
        return apiError(409, "conflict", "user owns 1 API key(s)", { api_key_count: 1 });
      }),
    );
    const user = userEvent.setup();

    renderUsers();

    await deleteFromPane(user, "operator");
    await user.click(
      within(await screen.findByRole("dialog", { name: "Delete user “operator”?" })).getByRole(
        "button",
        { name: "Delete user" },
      ),
    );
    const cascade = await screen.findByRole("dialog", {
      name: "Delete user “operator” and revoke 1 API key?",
    });
    await user.click(within(cascade).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(revokeFlags).toEqual([null]);
    expect(screen.getByText("operator")).toBeInTheDocument();
  });

  it("shows a failed delete in the account's pane and keeps the account", async () => {
    serveUsers([makeUserView({ id: 7, username: "lily", role: "user" })]);
    server.use(http.delete("/api/users/7", () => apiError(500, "internal", "database is locked")));
    const user = userEvent.setup();

    renderUsers();

    await deleteFromPane(user, "lily");
    await user.click(
      within(await screen.findByRole("dialog", { name: "Delete user “lily”?" })).getByRole(
        "button",
        { name: "Delete user" },
      ),
    );

    expect(
      await within(screen.getByRole("group", { name: "Edit lily" })).findByRole("alert"),
    ).toHaveTextContent("database is locked");
    expect(screen.queryByText("Deleted lily")).not.toBeInTheDocument();
  });
});

describe("Users on the phone", () => {
  beforeEach(() => serveMe());

  it("lists each account as a row to its page, with its role and one more fact", async () => {
    serveUsers([
      makeUserView({ id: 1, username: "operator", role: "admin" }),
      makeUserView({
        id: 2,
        username: "apikey-admin",
        role: "admin",
        api_key_count: 1,
        service_account: true,
      }),
      makeUserView({ id: 7, username: "lily", role: "user", auto_approve: true }),
      makeUserView({ id: 8, username: "kim", role: "user" }),
    ]);

    renderUsers();

    const list = await screen.findByRole("list", { name: "Users" });
    const links = within(list).getAllByRole("link");
    expect(links.map((link) => link.getAttribute("href"))).toEqual([
      "/admin/settings/access/users/1",
      "/admin/settings/access/users/2",
      "/admin/settings/access/users/7",
      "/admin/settings/access/users/8",
    ]);
    expect(links.map((link) => link.textContent)).toEqual([
      "Ooperator Admin · You",
      "Aapikey-admin Service account · 1 key",
      "Llily Household · auto-approve",
      "Kkim Household",
    ]);
    expect(within(list).queryByRole("switch")).toBeNull();
    expect(screen.getByRole("button", { name: "Add user" })).toHaveTextContent("");
  });
});

describe("A user's page", () => {
  beforeEach(() => serveMe());

  function renderPage(id: number) {
    return renderWithProviders(
      <>
        <Routes>
          <Route path="/admin/settings/access" element={<p>Access list</p>} />
          <Route path="/admin/settings/access/users/:id" element={<UserPage />} />
        </Routes>
        <Toaster />
      </>,
      [`/admin/settings/access/users/${id}`],
    );
  }

  it("carries a household member's role, auto-approve switch and no keys", async () => {
    const patches: unknown[] = [];
    const backend = { user: makeUserView({ id: 7, username: "lily", role: "user" }) };
    server.use(
      http.get("/api/users", () => HttpResponse.json([backend.user])),
      http.patch("/api/users/7", async ({ request }) => {
        const body = (await request.json()) as { auto_approve: boolean };
        patches.push(body);
        backend.user = { ...backend.user, auto_approve: body.auto_approve };
        return HttpResponse.json(backend.user);
      }),
    );
    const user = userEvent.setup();

    renderPage(7);

    expect(await screen.findByRole("heading", { level: 1, name: "lily" })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Access" })).toHaveAttribute(
      "href",
      "/admin/settings/access",
    );
    expect(screen.getByText("Household")).toBeInTheDocument();
    expect(screen.getByText("API keys").nextElementSibling).toHaveTextContent("None");
    const toggle = screen.getByRole("switch", { name: "Auto-approve requests" });
    await waitFor(() => expect(toggle).toBeEnabled());
    await user.click(toggle);
    await waitFor(() => expect(patches).toEqual([{ auto_approve: true }]));
    expect(screen.getByRole("button", { name: "Edit user" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "New API key" })).toBeNull();
  });

  it("opens Edit user as a dialog", async () => {
    serveUsers([makeUserView({ id: 7, username: "lily", role: "user" })]);
    const user = userEvent.setup();

    renderPage(7);

    await user.click(await screen.findByRole("button", { name: "Edit user" }));
    const dialog = await screen.findByRole("dialog", { name: "Edit lily" });
    expect(within(dialog).getByLabelText("Username")).toHaveValue("lily");
  });

  it("lists a service account's keys and offers a new one, without auto-approve", async () => {
    server.use(
      http.get("/api/users", () =>
        HttpResponse.json([
          makeUserView({
            id: 2,
            username: "apikey-admin",
            role: "admin",
            api_key_count: 1,
            service_account: true,
          }),
        ]),
      ),
      http.get("/api/users/2/keys", () =>
        HttpResponse.json([makeApiKeyView({ id: 3, name: "automation" })]),
      ),
    );

    renderPage(2);

    expect(await screen.findByText("Service account")).toBeInTheDocument();
    expect(screen.queryByRole("switch")).toBeNull();
    expect(
      await screen.findByRole("list", { name: "API keys for apikey-admin" }),
    ).toHaveTextContent("automation");
    expect(screen.getByRole("button", { name: "New API key" })).toBeInTheDocument();
  });

  it("goes back to the list once the account is deleted", async () => {
    const backend = { users: [makeUserView({ id: 7, username: "lily", role: "user" })] };
    server.use(
      http.get("/api/users", () => HttpResponse.json(backend.users)),
      http.delete("/api/users/7", () => {
        backend.users = [];
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const user = userEvent.setup();

    renderPage(7);

    await user.click(await screen.findByRole("button", { name: "Delete user" }));
    await user.click(
      within(await screen.findByRole("dialog", { name: "Delete user “lily”?" })).getByRole(
        "button",
        { name: "Delete user" },
      ),
    );

    expect(await screen.findByText("Access list")).toBeInTheDocument();
    expect(await screen.findByText("Deleted lily")).toBeInTheDocument();
  });

  it("opens the Access rows instead from lg", async () => {
    stubDesktop();
    serveUsers([makeUserView({ id: 7, username: "lily", role: "user" })]);

    renderPage(7);

    expect(await screen.findByText("Access list")).toBeInTheDocument();
  });
});
