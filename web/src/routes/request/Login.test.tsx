import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes } from "react-router";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { loginRateLimited, makeMeResponse } from "@/test/fixtures";
import { Login } from "@/routes/request/Login";
import { useDirtyRegistration } from "@/components/primitives/unsaved-changes";
import { clearCsrfCookie, setCsrfCookie } from "@/test/csrf";

beforeEach(() => {
  setCsrfCookie();
});

afterEach(() => {
  clearCsrfCookie();
});

function renderLogin() {
  return renderWithProviders(
    <Routes>
      <Route path="/request" element={<Login />} />
      <Route path="/request/browse" element={<div>Browse screen</div>} />
    </Routes>,
    ["/request"],
  );
}

function renderLoginFrom(from: string) {
  return renderWithProviders(
    <Routes>
      <Route path="/request" element={<Login />} />
      <Route path="/request/browse" element={<div>Browse screen</div>} />
      <Route path="/request/me" element={<div>My requests screen</div>} />
    </Routes>,
    [{ pathname: "/request", state: { from } }],
  );
}

// A guarded source with unsaved edits that stays mounted across the redirect.
function UnsavedEdits() {
  useDirtyRegistration("account.password", "Password", true);
  return null;
}

function renderLoginOverUnsavedEdits() {
  return renderWithProviders(
    <>
      <UnsavedEdits />
      <Routes>
        <Route path="/request" element={<Login />} />
        <Route path="/request/browse" element={<div>Browse screen</div>} />
      </Routes>
    </>,
    ["/request"],
  );
}

describe("portal Login", () => {
  it("redirects to browse when already authenticated", async () => {
    server.use(http.get("/api/request/me", () => HttpResponse.json(makeMeResponse())));

    renderLogin();

    expect(await screen.findByText("Browse screen")).toBeInTheDocument();
  });

  it("signs in with username + password and navigates to browse", async () => {
    const user = userEvent.setup();
    let body: unknown = null;
    server.use(
      http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })),
      http.post("/api/login", async ({ request }) => {
        body = await request.json();
        return new HttpResponse(null, { status: 200 });
      }),
    );

    renderLogin();

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    await user.type(screen.getByLabelText(/password/i), "hunter2");
    await user.click(screen.getByRole("button", { name: /sign in|log in/i }));

    await vi.waitFor(() => expect(body).toEqual({ username: "ivan", password: "hunter2" }));
    expect(await screen.findByText("Browse screen")).toBeInTheDocument();
  });

  it("submits the login form on Enter from the password field", async () => {
    const user = userEvent.setup();
    let body: unknown = null;
    server.use(
      http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })),
      http.post("/api/login", async ({ request }) => {
        body = await request.json();
        return new HttpResponse(null, { status: 200 });
      }),
    );

    renderLogin();

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    // Enter from within a field must submit the form — no button click.
    await user.type(screen.getByLabelText(/password/i), "hunter2{Enter}");

    await vi.waitFor(() => expect(body).toEqual({ username: "ivan", password: "hunter2" }));
    expect(await screen.findByText("Browse screen")).toBeInTheDocument();
  });

  it("titles the form for requesting, as its own page", async () => {
    server.use(http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })));

    renderLogin();

    expect(
      await screen.findByRole("heading", {
        level: 1,
        name: "Sign in to request movies and series",
      }),
    ).toBeVisible();
    expect(screen.getByRole("main")).toHaveTextContent("You stay signed in for 30 days");
  });

  it("returns the visitor to the deep link that sent them to the login", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })),
      http.post("/api/login", () => new HttpResponse(null, { status: 200 })),
    );

    renderLoginFrom("/request/me");

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    await user.type(screen.getByLabelText(/password/i), "hunter2");
    await user.click(screen.getByRole("button", { name: /sign in|log in/i }));

    expect(await screen.findByText("My requests screen")).toBeInTheDocument();
  });

  it("ignores a destination outside the portal", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })),
      http.post("/api/login", () => new HttpResponse(null, { status: 200 })),
    );

    renderLoginFrom("/admin/settings/access");

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    await user.type(screen.getByLabelText(/password/i), "hunter2");
    await user.click(screen.getByRole("button", { name: /sign in|log in/i }));

    expect(await screen.findByText("Browse screen")).toBeInTheDocument();
  });

  it("redirects an authenticated visitor past unsaved edits with no discard prompt", async () => {
    server.use(http.get("/api/request/me", () => HttpResponse.json(makeMeResponse())));

    renderLoginOverUnsavedEdits();

    expect(await screen.findByText("Browse screen")).toBeInTheDocument();
    expect(
      screen.queryByRole("dialog", { name: "Discard unsaved changes?" }),
    ).not.toBeInTheDocument();
  });

  it("navigates after sign-in past unsaved edits with no discard prompt", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })),
      http.post("/api/login", () => new HttpResponse(null, { status: 200 })),
    );

    renderLoginOverUnsavedEdits();

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    await user.type(screen.getByLabelText(/password/i), "hunter2");
    await user.click(screen.getByRole("button", { name: /sign in|log in/i }));

    expect(await screen.findByText("Browse screen")).toBeInTheDocument();
    expect(
      screen.queryByRole("dialog", { name: "Discard unsaved changes?" }),
    ).not.toBeInTheDocument();
  });
});

describe("portal Login names why a sign-in failed", () => {
  async function signInAgainst(response: () => Response) {
    const user = userEvent.setup();
    server.use(
      http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })),
      http.post("/api/login", response),
    );
    renderLogin();
    await user.type(await screen.findByLabelText("Username"), "alex");
    await user.type(screen.getByLabelText("Password"), "hunter2");
    await user.click(screen.getByRole("button", { name: "Sign in" }));
  }

  it("says a throttled sign-in must wait, not that the password was wrong", async () => {
    await signInAgainst(() => loginRateLimited(120));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Too many attempts. Try again in 2 minutes.",
    );
    expect(screen.queryByText("Browse screen")).not.toBeInTheDocument();
  });

  it("says the server cannot be reached on a server error", async () => {
    await signInAgainst(() => new HttpResponse(null, { status: 502 }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Can't reach cider. The server isn't responding.",
    );
  });

  it("says the server cannot be reached when the request never arrives", async () => {
    await signInAgainst(() => HttpResponse.error());

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Can't reach cider. The server isn't responding.",
    );
  });
});
