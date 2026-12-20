import { describe, expect, it } from "vitest";
import { screen } from "@testing-library/react";
import type { QueryClient } from "@tanstack/react-query";
import { Route, Routes, useLocation } from "react-router";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { createAppQueryClient } from "@/lib/queryClient";
import { useMyRequests } from "@/hooks/useRequestPortal";
import { useDirtyRegistration } from "@/components/primitives/unsaved-changes";
import { requestKeys } from "@/lib/requestQueryKeys";
import { RequireRequestUser } from "@/routes/request/RequireRequestUser";

function LoginProbe() {
  const location = useLocation();
  const from = (location.state as { from?: string } | null)?.from ?? "(none)";
  return <div>Login screen from {from}</div>;
}

function RequestsProbe() {
  useMyRequests();
  return <div>Protected requests</div>;
}

function DirtyBrowse() {
  useDirtyRegistration("account.password", "Password", true);
  return <div>Protected browse</div>;
}

function renderGuarded({
  dirty = false,
  ...options
}: { queryClient?: QueryClient; dirty?: boolean } = {}) {
  return renderWithProviders(
    <Routes>
      <Route path="/request" element={<LoginProbe />} />
      <Route
        path="/request/browse"
        element={
          <RequireRequestUser>
            {dirty ? <DirtyBrowse /> : <div>Protected browse</div>}
          </RequireRequestUser>
        }
      />
    </Routes>,
    ["/request/browse"],
    options,
  );
}

describe("RequireRequestUser", () => {
  it("redirects an unauthenticated guest to the login route", async () => {
    server.use(http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })));

    renderGuarded();

    expect(await screen.findByText(/Login screen/)).toBeInTheDocument();
    expect(screen.queryByText("Protected browse")).not.toBeInTheDocument();
  });

  it("renders the protected content for an authenticated user", async () => {
    server.use(
      http.get("/api/request/me", () =>
        HttpResponse.json({ id: 1, username: "ivan", auto_approve: false }),
      ),
    );

    renderGuarded();

    expect(await screen.findByText("Protected browse")).toBeInTheDocument();
    expect(screen.queryByText(/Login screen/)).not.toBeInTheDocument();
  });

  it("carries the attempted location so the login can restore it", async () => {
    server.use(http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })));

    renderGuarded();

    expect(await screen.findByText("Login screen from /request/browse")).toBeInTheDocument();
  });

  it("redirects when the session expires mid-visit and the me query re-validates to 401", async () => {
    let alive = true;
    server.use(
      http.get("/api/request/me", () =>
        alive
          ? HttpResponse.json({ id: 1, username: "ivan", auto_approve: false })
          : new HttpResponse(null, { status: 401 }),
      ),
    );
    const queryClient = testQueryClient();

    renderGuarded({ queryClient });
    expect(await screen.findByText("Protected browse")).toBeInTheDocument();

    // Session dies server-side; force the guard to re-check identity (what the
    // 401 handler / a poll would do). Stale `me` data must no longer read as
    // authenticated.
    alive = false;
    await queryClient.invalidateQueries({ queryKey: requestKeys.me(), exact: true });

    expect(await screen.findByText(/Login screen/)).toBeInTheDocument();
    expect(screen.queryByText("Protected browse")).not.toBeInTheDocument();
  });

  it("redirects to the login with no discard prompt when the session expires over unsaved edits", async () => {
    let alive = true;
    server.use(
      http.get("/api/request/me", () =>
        alive
          ? HttpResponse.json({ id: 1, username: "ivan", auto_approve: false })
          : new HttpResponse(null, { status: 401 }),
      ),
    );
    const queryClient = testQueryClient();

    renderGuarded({ queryClient, dirty: true });
    expect(await screen.findByText("Protected browse")).toBeInTheDocument();

    alive = false;
    await queryClient.invalidateQueries({ queryKey: requestKeys.me(), exact: true });

    expect(await screen.findByText("Login screen from /request/browse")).toBeInTheDocument();
    expect(
      screen.queryByRole("dialog", { name: "Discard unsaved changes?" }),
    ).not.toBeInTheDocument();
  });

  it("redirects without a reload when a data call 401s after the session expires", async () => {
    let meCalls = 0;
    server.use(
      http.get("/api/request/me", () => {
        meCalls += 1;
        return meCalls === 1
          ? HttpResponse.json({ id: 1, username: "ivan", auto_approve: false })
          : new HttpResponse(null, { status: 401 });
      }),
      http.get("/api/request/me/requests", () => new HttpResponse(null, { status: 401 })),
    );
    const queryClient = createAppQueryClient();

    renderWithProviders(
      <Routes>
        <Route path="/request" element={<LoginProbe />} />
        <Route
          path="/request/browse"
          element={
            <RequireRequestUser>
              <RequestsProbe />
            </RequireRequestUser>
          }
        />
      </Routes>,
      ["/request/browse"],
      { queryClient },
    );

    expect(await screen.findByText(/Login screen/)).toBeInTheDocument();
    expect(screen.queryByText("Protected requests")).not.toBeInTheDocument();
  });
});
