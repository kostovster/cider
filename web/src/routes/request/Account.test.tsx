import { describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { RequireRequestUser } from "@/routes/request/RequireRequestUser";
import { Account } from "@/routes/request/Account";

const PORTAL_USER = { id: 4, username: "ivan", role: "user", auto_approve: false };

function portalSession() {
  let alive = true;
  server.use(
    http.get("/api/request/me", () =>
      alive ? HttpResponse.json(PORTAL_USER) : new HttpResponse(null, { status: 401 }),
    ),
  );
  return {
    expire: () => {
      alive = false;
    },
  };
}

function renderAccount(entry = "/request/account") {
  return renderWithProviders(
    <Routes>
      <Route path="/request" element={<p>Portal login</p>} />
      <Route
        path="/request/account"
        element={
          <RequireRequestUser>
            <Account />
          </RequireRequestUser>
        }
      />
    </Routes>,
    [entry],
  );
}

async function submitPasswordChange(currentPassword: string) {
  const user = userEvent.setup();
  await user.type(await screen.findByLabelText("Current password"), currentPassword);
  await user.type(screen.getByLabelText("New password"), "new-pass");
  await user.type(screen.getByLabelText("Confirm new password"), "new-pass");
  await user.click(screen.getByRole("button", { name: "Change password" }));
}

describe("request Account", () => {
  it("brings a deep-linked account group into focus", async () => {
    portalSession();

    renderAccount("/request/account#password");

    const password = await screen.findByRole("region", { name: "Password" });
    await waitFor(() => expect(password).toHaveFocus());
  });

  it("shows the signed-in portal user as Household", async () => {
    portalSession();

    renderAccount();

    const profile = await screen.findByRole("region", { name: "Profile" });
    expect(within(profile).getByText("ivan")).toBeInTheDocument();
    expect(within(profile).getByText("Household")).toBeInTheDocument();
  });

  it("changes the password through the portal client and lands on the portal login", async () => {
    const session = portalSession();
    let body: unknown = null;
    server.use(
      http.post("/api/me/password", async ({ request }) => {
        body = await request.json();
        session.expire();
        return new HttpResponse(null, { status: 200 });
      }),
    );

    renderAccount();
    await submitPasswordChange("old-pass");

    expect(await screen.findByText("Portal login")).toBeInTheDocument();
    expect(body).toEqual({ current_password: "old-pass", new_password: "new-pass" });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("marks the current password incorrect on a 401 while the session is still live", async () => {
    portalSession();
    server.use(http.post("/api/me/password", () => new HttpResponse(null, { status: 401 })));

    renderAccount();
    await submitPasswordChange("wrong-pass");

    expect(await screen.findByText("Current password is incorrect")).toBeInTheDocument();
    expect(screen.queryByText("Portal login")).not.toBeInTheDocument();
  });

  it("sends an expired session to the portal login instead of blaming the password", async () => {
    const session = portalSession();
    server.use(
      http.post("/api/me/password", () => {
        session.expire();
        return new HttpResponse(null, { status: 401 });
      }),
    );

    renderAccount();
    await submitPasswordChange("old-pass");

    expect(await screen.findByText("Portal login")).toBeInTheDocument();
    expect(screen.queryByText("Current password is incorrect")).not.toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});
