import { afterEach, describe, expect, it } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { QueryClient } from "@tanstack/react-query";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { makeIdentity } from "@/test/fixtures";
import { queryKeys } from "@/lib/queryKeys";
import { RequireAdmin } from "@/routes/admin/RequireAdmin";
import { useDirtyRegistration } from "@/components/primitives/unsaved-changes";
import { clearCsrfCookie, setCsrfCookie } from "@/test/csrf";

afterEach(() => {
  clearCsrfCookie();
});

function renderGuard() {
  return renderWithProviders(
    <Routes>
      <Route
        path="/admin"
        element={
          <RequireAdmin>
            <div>Admin area</div>
          </RequireAdmin>
        }
      />
      <Route path="/request" element={<div>Request portal</div>} />
    </Routes>,
    ["/admin"],
  );
}

function DirtyAdminArea() {
  useDirtyRegistration("account.password", "Password", true);
  return <div>Admin area</div>;
}

function renderGuardOverUnsavedEdits(): QueryClient {
  const queryClient = testQueryClient();
  renderWithProviders(
    <Routes>
      <Route
        path="/admin"
        element={
          <RequireAdmin>
            <DirtyAdminArea />
          </RequireAdmin>
        }
      />
      <Route path="/request" element={<div>Request portal</div>} />
    </Routes>,
    ["/admin"],
    { queryClient },
  );
  return queryClient;
}

describe("RequireAdmin", () => {
  it("renders admin content for an admin session", async () => {
    server.use(http.get("/api/me", () => HttpResponse.json(makeIdentity({ role: "admin" }))));

    renderGuard();

    expect(await screen.findByText("Admin area")).toBeInTheDocument();
    expect(screen.queryByText("Request portal")).not.toBeInTheDocument();
  });

  it("redirects a user-tier session to the request portal without looping", async () => {
    server.use(http.get("/api/me", () => HttpResponse.json(makeIdentity({ role: "user" }))));

    renderGuard();

    expect(await screen.findByText("Request portal")).toBeInTheDocument();
    expect(screen.queryByText("Admin area")).not.toBeInTheDocument();
  });

  it("renders the admin login inline on a 401 (no redirect to the portal)", async () => {
    server.use(
      http.get("/api/me", () => new HttpResponse(null, { status: 401 })),
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
    );

    renderGuard();

    expect(await screen.findByLabelText(/password/i)).toBeInTheDocument();
    expect(screen.queryByText("Request portal")).not.toBeInTheDocument();
    expect(screen.queryByText("Admin area")).not.toBeInTheDocument();
  });

  it("shows a retryable error (not the login screen) on a non-401 failure", async () => {
    server.use(http.get("/api/me", () => new HttpResponse(null, { status: 500 })));

    renderGuard();

    expect(await screen.findByRole("button", { name: /retry|try again/i })).toBeInTheDocument();
    expect(screen.queryByLabelText(/password/i)).not.toBeInTheDocument();
  });

  it("shows the post-auth-failure copy without resetting the form when /api/me 401s after a 201 bootstrap", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/me", () => new HttpResponse(null, { status: 401 })),
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })),
      http.post("/api/bootstrap", () => new HttpResponse(null, { status: 201 })),
    );

    renderGuard();

    await user.type(await screen.findByLabelText(/username/i), "root");
    await user.type(screen.getByLabelText(/password/i), "s3cret-pass");
    await user.type(await screen.findByLabelText(/token/i), "boot-tok-1");
    setCsrfCookie();
    await user.click(screen.getByRole("button", { name: /create|continue/i }));

    expect(await screen.findByText(/couldn't confirm your session/i)).toBeInTheDocument();
    // No silent reset: the username the operator typed is still there.
    expect(screen.getByLabelText(/username/i)).toHaveValue("root");
    // Switched off first-visit copy — the create-admin heading is gone.
    expect(screen.queryByText(/create your admin account/i)).not.toBeInTheDocument();
  });

  it("invalidates both me and bootstrapStatus after a successful login", async () => {
    const user = userEvent.setup();
    let statusCalls = 0;
    let meCalls = 0;
    server.use(
      http.get("/api/me", () => {
        meCalls += 1;
        return new HttpResponse(null, { status: 401 });
      }),
      http.get("/api/bootstrap/status", () => {
        statusCalls += 1;
        return HttpResponse.json({ needed: false });
      }),
      http.post("/api/login", () => new HttpResponse(null, { status: 200 })),
    );

    renderGuard();

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    await user.type(screen.getByLabelText(/password/i), "hunter2");
    const meBefore = meCalls;
    const statusBefore = statusCalls;
    setCsrfCookie();
    await user.click(screen.getByRole("button", { name: /sign in|log in/i }));

    await waitFor(() => expect(meCalls).toBeGreaterThan(meBefore));
    await waitFor(() => expect(statusCalls).toBeGreaterThan(statusBefore));
  });

  it("renders the login in place with no discard prompt when the session expires over unsaved edits", async () => {
    let alive = true;
    server.use(
      http.get("/api/me", () =>
        alive
          ? HttpResponse.json(makeIdentity({ role: "admin" }))
          : new HttpResponse(null, { status: 401 }),
      ),
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
    );

    const queryClient = renderGuardOverUnsavedEdits();
    expect(await screen.findByText("Admin area")).toBeInTheDocument();

    alive = false;
    await queryClient.invalidateQueries({ queryKey: queryKeys.me() });

    expect(await screen.findByLabelText(/password/i)).toBeInTheDocument();
    expect(screen.queryByText("Admin area")).not.toBeInTheDocument();
    expect(
      screen.queryByRole("dialog", { name: "Discard unsaved changes?" }),
    ).not.toBeInTheDocument();
  });

  it("redirects a session demoted to user-tier over unsaved edits with no discard prompt", async () => {
    let role: "admin" | "user" = "admin";
    server.use(http.get("/api/me", () => HttpResponse.json(makeIdentity({ role }))));

    const queryClient = renderGuardOverUnsavedEdits();
    expect(await screen.findByText("Admin area")).toBeInTheDocument();

    role = "user";
    await queryClient.invalidateQueries({ queryKey: queryKeys.me() });

    expect(await screen.findByText("Request portal")).toBeInTheDocument();
    expect(
      screen.queryByRole("dialog", { name: "Discard unsaved changes?" }),
    ).not.toBeInTheDocument();
  });
});
