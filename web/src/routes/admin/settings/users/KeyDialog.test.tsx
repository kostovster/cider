import { beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { apiError, makeUserView } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { held, openPane, renderUsers, rowFor, serveMe, serveUsers } from "@/test/users";

async function newKeyDialog(user: UserEvent, username: string): Promise<HTMLElement> {
  const pane = await openPane(user, username);
  await user.click(within(pane).getByRole("button", { name: "New API key" }));
  return screen.findByRole("dialog", { name: `API key for ${username}` });
}

describe("The New API key dialog", () => {
  beforeEach(() => {
    stubDesktop();
    serveMe();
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
});
