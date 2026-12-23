import { beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { apiError, makeUserView } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { openPane, renderUsers, rowFor, serveMe, serveUsers } from "@/test/users";

async function deleteFromPane(user: UserEvent, username: string): Promise<void> {
  const pane = await openPane(user, username);
  await user.click(within(pane).getByRole("button", { name: "Delete user" }));
}

describe("Deleting a user", () => {
  beforeEach(() => {
    stubDesktop();
    serveMe();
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
