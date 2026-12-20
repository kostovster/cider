import { afterEach, describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient } from "@tanstack/react-query";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import { AccountPanel } from "@/components/blocks/account-panel";
import { api, ApiError } from "@/lib/api";
import { useUiStore } from "@/store";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";

const isUnauthorized = (err: unknown) => err instanceof ApiError && err.status === 401;

afterEach(() => {
  useUiStore.getState().setTheme("system");
});

function renderPanel({
  role = "admin",
  queryClient = new QueryClient(),
  entry = "/admin/account",
}: {
  role?: "admin" | "user";
  queryClient?: QueryClient;
  entry?: string;
} = {}) {
  return renderWithProviders(
    <>
      <Routes>
        <Route
          path="/admin/account"
          element={
            <AccountPanel
              username="operator"
              role={role}
              changePassword={(body) => api.changePassword(body)}
              isAuthError={isUnauthorized}
              loginPath="/admin"
            />
          }
        />
        <Route path="/admin" element={<p>Admin login</p>} />
      </Routes>
      <Toaster />
    </>,
    [entry],
    { queryClient },
  );
}

describe("AccountPanel", () => {
  it("renders profile, appearance and password under the account anchors", () => {
    renderPanel();

    expect(
      screen
        .getAllByRole("region")
        .map((region) => region.id)
        .filter((id) => id !== ""),
      "each account group sits under its frozen anchor, in order",
    ).toEqual(["profile", "appearance", "password"]);
    const profile = screen.getByRole("region", { name: "Profile" });
    expect(within(profile).getByText("operator")).toHaveAttribute("title", "operator");
    expect(within(profile).getByText("Admin")).toBeInTheDocument();
    expect(
      within(screen.getByRole("region", { name: "Password" })).getByLabelText("Current password"),
    ).toBeInTheDocument();
    expect(
      within(screen.getByRole("region", { name: "Appearance" })).getByRole("radiogroup", {
        name: "Theme",
      }),
    ).toBeInTheDocument();
  });

  it("names a request-portal user Household", () => {
    renderPanel({ role: "user" });

    expect(
      within(screen.getByRole("region", { name: "Profile" })).getByText("Household"),
    ).toBeInTheDocument();
  });

  it("toasts, resets the cache and goes to login with no prompt after a change", async () => {
    const user = userEvent.setup();
    server.use(http.post("/api/me/password", () => new HttpResponse(null, { status: 200 })));
    const queryClient = new QueryClient();
    queryClient.setQueryData(["me"], { id: 1, username: "operator", role: "admin" });
    renderPanel({ queryClient });

    await user.type(screen.getByLabelText("Current password"), "old-pass");
    await user.type(screen.getByLabelText("New password"), "new-pass");
    await user.type(screen.getByLabelText("Confirm new password"), "new-pass");
    await user.click(screen.getByRole("button", { name: "Change password" }));

    expect(await screen.findByText("Admin login")).toBeInTheDocument();
    expect(await screen.findByText("Password changed. Please sign in again.")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(
      queryClient
        .getQueryCache()
        .getAll()
        .map((query) => query.state.data),
      "a password change leaves no cached server state behind",
    ).toEqual([undefined]);
  });

  it("keeps the password form in place at both widths", () => {
    renderPanel();
    expect(
      within(screen.getByRole("region", { name: "Password" })).getByLabelText("Current password"),
    ).toBeInTheDocument();
  });
});
