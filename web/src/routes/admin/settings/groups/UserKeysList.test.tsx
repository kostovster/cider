import { describe, expect, it, onTestFinished } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import type { ApiKeyView } from "@/lib/api";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError, makeApiKeyView, makeUserView } from "@/test/fixtures";
import { UserKeysList } from "@/routes/admin/settings/groups/UserKeysList";

const NOW_SECS = Math.floor(Date.now() / 1000);

function renderKeys(revokedFocus: (keysRemain: boolean) => HTMLElement | null = () => null) {
  return renderWithProviders(
    <UserKeysList
      id="keys"
      user={makeUserView({ id: 1, username: "operator", role: "admin", api_key_count: 2 })}
      revokedFocus={revokedFocus}
    />,
  );
}

function serveKeys(backend: { keys: ApiKeyView[] }) {
  server.use(
    http.get("/api/users/1/keys", () => HttpResponse.json(backend.keys)),
    http.get("/api/users", () => HttpResponse.json([])),
  );
}

async function chooseRevoke(user: UserEvent, keyName: string) {
  await user.click(await screen.findByRole("button", { name: `Revoke ${keyName}` }));
}

describe("UserKeysList", () => {
  it("lists each key with its prefix and when it was last used", async () => {
    serveKeys({
      keys: [
        makeApiKeyView({ id: 3, name: "home-assistant", prefix: "AbCd1234", last_used_at: null }),
        makeApiKeyView({
          id: 4,
          name: "backup",
          prefix: "EfGh5678",
          last_used_at: NOW_SECS - 2 * 3600,
        }),
      ],
    });

    renderKeys();

    const list = await screen.findByRole("list", { name: "API keys for operator" });
    const rows = within(list).getAllByRole("listitem");
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveTextContent("home-assistant");
    expect(rows[0]).toHaveTextContent("AbCd1234… · never used");
    expect(rows[1]).toHaveTextContent("backup");
    expect(rows[1]).toHaveTextContent("last used 2h ago");
  });

  it("revokes a key only once the confirm is accepted", async () => {
    const backend = {
      keys: [
        makeApiKeyView({ id: 3, name: "home-assistant" }),
        makeApiKeyView({ id: 4, name: "backup", prefix: "EfGh5678" }),
      ],
    };
    const revoked: string[] = [];
    let keyReads = 0;
    server.use(
      http.get("/api/users/1/keys", () => {
        keyReads += 1;
        return HttpResponse.json(backend.keys);
      }),
      http.delete("/api/users/1/keys/:keyId", ({ params }) => {
        revoked.push(String(params.keyId));
        backend.keys = backend.keys.filter((key) => String(key.id) !== params.keyId);
        return new HttpResponse(null, { status: 204 });
      }),
    );
    const fallback = document.createElement("button");
    document.body.append(fallback);
    onTestFinished(() => fallback.remove());
    const focusRequests: boolean[] = [];
    const user = userEvent.setup();

    renderKeys((keysRemain) => {
      focusRequests.push(keysRemain);
      return fallback;
    });

    await chooseRevoke(user, "home-assistant");
    const confirm = await screen.findByRole("dialog", { name: "Revoke home-assistant?" });
    await user.click(within(confirm).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(revoked).toEqual([]);
    expect(screen.getByRole("button", { name: "Revoke home-assistant" })).toHaveFocus();

    await chooseRevoke(user, "home-assistant");
    await user.click(await screen.findByRole("button", { name: "Revoke key" }));

    await waitFor(() => expect(revoked).toEqual(["3"]));
    await waitFor(() => expect(screen.queryByText("home-assistant")).not.toBeInTheDocument());
    expect(screen.getByText("backup")).toBeInTheDocument();
    await waitFor(() => expect(fallback).toHaveFocus());
    expect(focusRequests).toEqual([true]);
    // The first load plus the revoke's refetch: the cancelled confirm refetched nothing.
    expect(keyReads).toBe(2);
  });

  it("shows a refused revoke inside the confirm and keeps the key", async () => {
    serveKeys({ keys: [makeApiKeyView({ id: 3, name: "home-assistant" })] });
    server.use(http.delete("/api/users/1/keys/3", () => apiError(404, "not_found", "not found")));
    const user = userEvent.setup();

    renderKeys();

    await chooseRevoke(user, "home-assistant");
    const confirm = await screen.findByRole("dialog", { name: "Revoke home-assistant?" });
    await user.click(within(confirm).getByRole("button", { name: "Revoke key" }));

    expect(await within(confirm).findByRole("alert")).toHaveTextContent("not found");
    expect(screen.getByText("home-assistant")).toBeInTheDocument();
  });

  it("moves focus off a key that turned out to be revoked already", async () => {
    const backend = {
      keys: [
        makeApiKeyView({ id: 3, name: "home-assistant" }),
        makeApiKeyView({ id: 4, name: "backup", prefix: "EfGh5678" }),
      ],
    };
    server.use(
      http.get("/api/users/1/keys", () => HttpResponse.json(backend.keys)),
      http.get("/api/users", () => HttpResponse.json([])),
      http.delete("/api/users/1/keys/3", () => {
        backend.keys = backend.keys.filter((key) => key.id !== 3);
        return apiError(404, "not_found", "not found");
      }),
    );
    const fallback = document.createElement("button");
    document.body.append(fallback);
    onTestFinished(() => fallback.remove());
    const focusRequests: boolean[] = [];
    const user = userEvent.setup();

    renderKeys((keysRemain) => {
      focusRequests.push(keysRemain);
      return fallback;
    });

    await chooseRevoke(user, "home-assistant");
    const confirm = await screen.findByRole("dialog", { name: "Revoke home-assistant?" });
    await user.click(within(confirm).getByRole("button", { name: "Revoke key" }));
    expect(await within(confirm).findByRole("alert")).toHaveTextContent("not found");
    await user.click(within(confirm).getByRole("button", { name: "Close" }));

    await waitFor(() => expect(screen.queryByText("home-assistant")).not.toBeInTheDocument());
    expect(screen.getByText("backup")).toBeInTheDocument();
    await waitFor(() => expect(fallback).toHaveFocus());
    expect(focusRequests).toEqual([true]);
  });

  it("returns focus to the key's Revoke after a revoke fails for another reason", async () => {
    serveKeys({ keys: [makeApiKeyView({ id: 3, name: "home-assistant" })] });
    server.use(
      http.delete("/api/users/1/keys/3", () => apiError(500, "internal", "database is locked")),
    );
    const focusRequests: boolean[] = [];
    const user = userEvent.setup();

    renderKeys((keysRemain) => {
      focusRequests.push(keysRemain);
      return null;
    });

    await chooseRevoke(user, "home-assistant");
    const confirm = await screen.findByRole("dialog", { name: "Revoke home-assistant?" });
    await user.click(within(confirm).getByRole("button", { name: "Revoke key" }));
    expect(await within(confirm).findByRole("alert")).toHaveTextContent("database is locked");
    await user.click(within(confirm).getByRole("button", { name: "Close" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Revoke home-assistant" })).toHaveFocus(),
    );
    expect(focusRequests).toEqual([]);
  });

  it("shows a retryable error when the keys fail to load", async () => {
    let failing = true;
    server.use(
      http.get("/api/users/1/keys", () =>
        failing
          ? apiError(500, "internal", "database is locked")
          : HttpResponse.json([makeApiKeyView({ name: "home-assistant" })]),
      ),
    );
    const user = userEvent.setup();

    renderKeys();

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Couldn't load API keys");
    expect(alert).toHaveTextContent("database is locked");

    failing = false;
    await user.click(within(alert).getByRole("button", { name: "Retry" }));

    expect(await screen.findByText("home-assistant")).toBeInTheDocument();
  });
});
