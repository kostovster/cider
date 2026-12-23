import { afterEach, describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { apiError, loginRateLimited } from "@/test/fixtures";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { clearCsrfCookie, setCsrfCookie } from "@/test/csrf";
import { LoginScreen } from "@/routes/admin/shell/login-screen";

afterEach(() => {
  clearCsrfCookie();
});

function renderLogin(onAuthenticated = vi.fn()) {
  renderWithProviders(<LoginScreen onAuthenticated={onAuthenticated} />);
  return onAuthenticated;
}

describe("LoginScreen", () => {
  it("keeps the sign-in card clear of the device's side insets", async () => {
    server.use(http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })));
    renderLogin();

    expect(await screen.findByRole("heading", { name: "Sign in to cider" })).toBeVisible();
    expect(screen.getByRole("main")).toHaveClass(
      "pr-[calc(16px+var(--inset-right))]",
      "pl-[calc(16px+var(--inset-left))]",
    );
  });

  it("logs in with username + password and signals authentication", async () => {
    const user = userEvent.setup();
    let body: unknown = null;
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
      http.post("/api/login", async ({ request }) => {
        body = await request.json();
        return new HttpResponse(null, { status: 200 });
      }),
    );
    const onAuthenticated = renderLogin();

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    await user.type(screen.getByLabelText(/password/i), "hunter2");
    setCsrfCookie();
    await user.click(screen.getByRole("button", { name: /sign in|log in/i }));

    await vi.waitFor(() => expect(onAuthenticated).toHaveBeenCalledOnce());
    expect(body).toEqual({ username: "ivan", password: "hunter2" });
  });

  it("says the username or password is wrong on a 401 and does not authenticate", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
      http.post("/api/login", () => apiError(401, "unauthorized", "invalid")),
    );
    const onAuthenticated = renderLogin();

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    await user.type(screen.getByLabelText(/password/i), "wrong");
    await user.click(screen.getByRole("button", { name: /sign in|log in/i }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Wrong username or password.");
    expect(onAuthenticated).not.toHaveBeenCalled();
  });

  it("renders the first-run create-admin form with a bootstrap-token field", async () => {
    server.use(http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })));
    renderLogin();

    // First run: the create-admin branch exposes the one-time token field.
    expect(await screen.findByLabelText(/token/i)).toBeInTheDocument();
    expect(screen.getByLabelText(/username/i)).toBeInTheDocument();
    expect(screen.getByLabelText(/password/i)).toBeInTheDocument();
  });

  it("says where the setup token is, with the command that prints it to copy", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })));
    renderLogin();

    expect(await screen.findByLabelText("Setup token")).toHaveAccessibleDescription(
      "It is in cider's log. With Docker:",
    );
    const command = "docker compose logs cider 2>&1 | grep bootstrap_token";
    expect(screen.getByText(command)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Copy" }));

    expect(await screen.findByRole("button", { name: "Copied" })).toBeInTheDocument();
    expect(await navigator.clipboard.readText()).toBe(command);
  });

  it("draws no Copy where the browser gives the page no clipboard", async () => {
    vi.stubGlobal("navigator", { ...navigator, clipboard: undefined });
    server.use(http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })));
    renderLogin();

    expect(await screen.findByLabelText("Setup token")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Copy" })).toBeNull();
    vi.unstubAllGlobals();
  });

  it("asks for a name and a password when one is empty", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })),
      http.post("/api/bootstrap", () => apiError(400, "bad_request", "password must not be empty")),
    );
    renderLogin();

    await user.type(await screen.findByLabelText("Setup token"), "boot-tok");
    await user.click(screen.getByRole("button", { name: "Create admin" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      /^Enter a username and a password\.$/,
    );
  });

  it("bootstraps the first admin and auto-logs-in on 201", async () => {
    const user = userEvent.setup();
    let body: unknown = null;
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })),
      http.post("/api/bootstrap", async ({ request }) => {
        body = await request.json();
        return new HttpResponse(null, { status: 201 });
      }),
    );
    const onAuthenticated = renderLogin();

    await user.type(await screen.findByLabelText(/username/i), "root");
    await user.type(screen.getByLabelText(/password/i), "s3cret-pass");
    await user.type(screen.getByLabelText(/token/i), "boot-tok-1");
    setCsrfCookie();
    await user.click(screen.getByRole("button", { name: /create|continue/i }));

    await vi.waitFor(() => expect(onAuthenticated).toHaveBeenCalledOnce());
    expect(body).toEqual({ username: "root", password: "s3cret-pass", token: "boot-tok-1" });
  });

  it("shows an in-card skeleton while the bootstrap status is pending (no form flash)", async () => {
    server.use(
      // Never resolves: the query stays pending so the skeleton branch renders.
      http.get("/api/bootstrap/status", () => new Promise<never>(() => {})),
    );
    renderLogin();

    expect(await screen.findByTestId("login-skeleton")).toBeInTheDocument();
    expect(screen.queryByLabelText(/password/i)).not.toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("says cider can't be reached (never the bare login form) when the status query fails", async () => {
    const user = userEvent.setup();
    let failing = true;
    server.use(
      http.get("/api/bootstrap/status", () =>
        failing ? new HttpResponse(null, { status: 500 }) : HttpResponse.json({ needed: false }),
      ),
    );
    renderLogin();

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Can't reach cider. The server isn't responding.",
    );
    expect(screen.queryByLabelText(/password/i)).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/username/i)).not.toBeInTheDocument();

    failing = false;
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByLabelText("Password")).toBeInTheDocument();
  });

  it("asks for the setup token after a refused one on first run", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })),
      http.post("/api/bootstrap", () => apiError(403, "forbidden", "forbidden")),
    );
    renderLogin();

    await user.type(await screen.findByLabelText("Username"), "root");
    await user.type(screen.getByLabelText("Password"), "s3cret-pass");
    await user.type(screen.getByLabelText("Setup token"), "wrong-tok");
    await user.click(screen.getByRole("button", { name: "Create admin" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Could not create the admin account. Check the setup token.",
    );
    expect(screen.getByLabelText("Setup token")).toBeInTheDocument();
  });

  it("shows the server's message for any other first-run refusal", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })),
      http.post("/api/bootstrap", () => apiError(409, "conflict", "username 'root' exists")),
    );
    renderLogin();

    await user.type(await screen.findByLabelText("Username"), "root");
    await user.type(screen.getByLabelText("Password"), "s");
    await user.type(screen.getByLabelText("Setup token"), "boot-tok");
    await user.click(screen.getByRole("button", { name: "Create admin" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("username 'root' exists");
  });

  it("says the session did not confirm when identity settles without one", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
      http.post("/api/login", () => new HttpResponse(null, { status: 200 })),
    );
    const onAuthenticated = vi.fn();
    renderWithProviders(
      <LoginScreen onAuthenticated={onAuthenticated} identityVerifying={false} />,
    );

    await user.type(await screen.findByLabelText("Username"), "owner");
    await user.type(screen.getByLabelText("Password"), "hunter2");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    setCsrfCookie();
    await user.click(screen.getByRole("button", { name: "Sign in" }));

    await vi.waitFor(() => expect(onAuthenticated).toHaveBeenCalledOnce());
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "We couldn't confirm your session after sign-in.",
    );
  });

  it("shows an actionable cookie error and does not authenticate when no session cookie lands", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
      http.post("/api/login", () => new HttpResponse(null, { status: 200 })),
    );
    const onAuthenticated = renderLogin();

    await user.type(await screen.findByLabelText(/username/i), "ivan");
    await user.type(screen.getByLabelText(/password/i), "hunter2");
    // No setCsrfCookie(): the server "succeeded" but the browser stored nothing.
    await user.click(screen.getByRole("button", { name: /sign in|log in/i }));

    expect(await screen.findByText(/no session cookie/i)).toBeInTheDocument();
    expect(onAuthenticated).not.toHaveBeenCalled();
  });

  it("maps an admin-exists bootstrap 403 to sign-in-instead copy and switches to the login form", async () => {
    const user = userEvent.setup();
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: true })),
      http.post("/api/bootstrap", () => apiError(403, "admin_exists", "an admin already exists")),
    );
    renderLogin();

    await user.type(await screen.findByLabelText(/username/i), "root");
    await user.type(screen.getByLabelText(/password/i), "s3cret-pass");
    await user.type(screen.getByLabelText(/token/i), "boot-tok-1");
    await user.click(screen.getByRole("button", { name: /create|continue/i }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "An admin account already exists. Sign in instead.",
    );
    // Switched to the login form: no setup-token field, sign-in affordance.
    expect(screen.queryByLabelText(/token/i)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /sign in/i })).toBeInTheDocument();
  });
});

describe("LoginScreen names why a sign-in failed", () => {
  async function signInAgainst(response: () => Response) {
    const user = userEvent.setup();
    server.use(
      http.get("/api/bootstrap/status", () => HttpResponse.json({ needed: false })),
      http.post("/api/login", response),
    );
    const onAuthenticated = renderLogin();
    await user.type(await screen.findByLabelText("Username"), "owner");
    await user.type(screen.getByLabelText("Password"), "hunter2");
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    return onAuthenticated;
  }

  it("says a throttled sign-in must wait, not that the password was wrong", async () => {
    const onAuthenticated = await signInAgainst(() => loginRateLimited(240));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Too many attempts. Try again in 4 minutes.",
    );
    expect(onAuthenticated).not.toHaveBeenCalled();
  });

  it("says the server cannot be reached on a server error", async () => {
    await signInAgainst(() => apiError(500, "internal", "boom"));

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
