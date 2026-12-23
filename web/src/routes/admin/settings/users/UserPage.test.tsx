import { beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Route, Routes } from "react-router";
import { Toaster } from "sonner";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeApiKeyView, makeUserView } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { serveMe, serveUsers } from "@/test/users";
import { UserPage } from "@/routes/admin/settings/users/UsersGroup";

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
