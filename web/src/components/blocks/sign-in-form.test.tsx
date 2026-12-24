import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { SignInForm, SignInScreen, SignInUnreachable } from "@/components/blocks/sign-in-form";
import { api } from "@/lib/api";
import { renderWithProviders } from "@/test/render";
import { apiError, loginRateLimited, loginUnauthorized } from "@/test/fixtures";
import { server } from "@/test/server";
import { clearCsrfCookie, setCsrfCookie } from "@/test/csrf";

afterEach(() => {
  clearCsrfCookie();
  Reflect.deleteProperty(navigator, "onLine");
  vi.useRealTimers();
});

function goOffline(value: boolean) {
  Object.defineProperty(navigator, "onLine", { configurable: true, get: () => !value });
  act(() => {
    window.dispatchEvent(new Event(value ? "offline" : "online"));
  });
}

function answerLogin(response: () => Response) {
  const bodies: unknown[] = [];
  server.use(
    http.post("/api/login", async ({ request }) => {
      bodies.push(await request.json());
      return response();
    }),
  );
  return bodies;
}

function renderForm({ setup = false, failure }: { setup?: boolean; failure?: string } = {}) {
  const onSignedIn = vi.fn();
  renderWithProviders(
    <SignInScreen heading="Sign in to cider">
      <SignInForm
        setup={setup}
        failure={failure}
        submit={(values) =>
          setup
            ? api.bootstrap(values)
            : api.login({ username: values.username, password: values.password })
        }
        onSignedIn={onSignedIn}
      />
    </SignInScreen>,
  );
  return onSignedIn;
}

async function signIn(user: ReturnType<typeof userEvent.setup>, password = "hunter2") {
  await user.type(screen.getByLabelText("Username"), "owner");
  await user.type(screen.getByLabelText("Password"), password);
  await user.click(screen.getByRole("button", { name: "Sign in" }));
}

describe("SignInForm", () => {
  it("draws the logo, the heading and the 30-day line under the button", () => {
    renderForm();

    expect(within(screen.getByRole("main")).getByRole("img", { name: "cider" })).toBeVisible();
    expect(screen.getByRole("heading", { level: 1, name: "Sign in to cider" })).toBeVisible();
    const button = screen.getByRole("button", { name: "Sign in" });
    expect(button.nextElementSibling).toHaveTextContent("You stay signed in for 30 days");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("sets each field label on the 20 px body line, as the drawn labels are", () => {
    renderForm();

    for (const name of ["Username", "Password"]) {
      const label = screen.getByText(name, { selector: "label" });
      expect(label).toHaveClass("text-body");
      expect(label).not.toHaveClass("leading-none");
    }
  });

  it("draws the error panel with the drawn 8 px corners", () => {
    renderForm({ failure: "We couldn't confirm your session after sign-in." });

    expect(screen.getByRole("alert")).toHaveClass("rounded-md");
    expect(screen.getByRole("alert")).not.toHaveClass("rounded-lg");
  });

  it("draws the fields without a shadow, as the drawn fields are", () => {
    renderForm({ setup: true });

    for (const name of ["Username", "Password", "Setup token"]) {
      expect(screen.getByLabelText(name)).not.toHaveClass("shadow-xs");
    }
  });

  it("signs in with the username and password once the session cookie lands", async () => {
    const user = userEvent.setup();
    const bodies = answerLogin(() => new HttpResponse(null, { status: 200 }));
    const onSignedIn = renderForm();
    setCsrfCookie();

    await signIn(user);

    await vi.waitFor(() => expect(onSignedIn).toHaveBeenCalledOnce());
    expect(bodies).toEqual([{ username: "owner", password: "hunter2" }]);
  });

  it("keeps the username, clears the password and marks it on a 401", async () => {
    const user = userEvent.setup();
    answerLogin(loginUnauthorized);
    const onSignedIn = renderForm();

    await signIn(user, "wrong");

    expect(await screen.findByRole("alert")).toHaveTextContent("Wrong username or password.");
    expect(screen.getByLabelText("Username")).toHaveValue("owner");
    const password = screen.getByLabelText("Password");
    expect(password).toHaveValue("");
    expect(password).toHaveAttribute("aria-invalid", "true");
    expect(onSignedIn).not.toHaveBeenCalled();
  });

  it("counts a throttled sign-in down to zero, then lets it try again", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    const advance = (ms: number) =>
      act(() => {
        vi.advanceTimersByTime(ms);
      });
    const user = userEvent.setup();
    const bodies = answerLogin(() => loginRateLimited(240));
    renderForm();

    await signIn(user);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Too many attempts. Try again in 4 minutes.",
    );
    expect(screen.getByRole("button", { name: "Try again in 4:00" })).toBeDisabled();
    advance(2_000);
    expect(screen.getByRole("button", { name: "Try again in 3:58" })).toBeDisabled();
    advance(237_000);
    expect(screen.getByRole("button", { name: "Try again in 0:01" })).toBeDisabled();
    advance(1_000);

    expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(bodies).toHaveLength(1);
  });

  it.each([
    [45, "45 seconds", "0:45"],
    [60, "1 minute", "1:00"],
    [1, "1 second", "0:01"],
  ])("words a %i s wait as %s", async (seconds, words, clock) => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    const user = userEvent.setup();
    answerLogin(() => loginRateLimited(seconds));
    renderForm();

    await signIn(user);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      `Too many attempts. Try again in ${words}.`,
    );
    expect(screen.getByRole("button", { name: `Try again in ${clock}` })).toBeDisabled();
  });

  it("says a server error can't reach cider and tries the same sign-in again", async () => {
    const user = userEvent.setup();
    let failing = true;
    const bodies = answerLogin(() =>
      failing ? apiError(503, "internal", "boom") : new HttpResponse(null, { status: 200 }),
    );
    const onSignedIn = renderForm();

    await signIn(user);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Can't reach cider. The server isn't responding.",
    );
    failing = false;
    setCsrfCookie();
    await user.click(screen.getByRole("button", { name: "Try again" }));

    await vi.waitFor(() => expect(onSignedIn).toHaveBeenCalledOnce());
    expect(bodies).toEqual([
      { username: "owner", password: "hunter2" },
      { username: "owner", password: "hunter2" },
    ]);
  });

  it("says a sign-in that never got an answer can't reach cider", async () => {
    const user = userEvent.setup();
    answerLogin(() => HttpResponse.error());
    renderForm();

    await signIn(user);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Can't reach cider. The server isn't responding.",
    );
    expect(screen.getByRole("button", { name: "Try again" })).toBeEnabled();
  });

  it("waits while the browser is offline and signs in once it is back", async () => {
    const user = userEvent.setup();
    const bodies = answerLogin(() => new HttpResponse(null, { status: 200 }));
    const onSignedIn = renderForm();
    setCsrfCookie();

    goOffline(true);
    await user.type(screen.getByLabelText("Username"), "owner");
    await user.type(screen.getByLabelText("Password"), "hunter2{Enter}");

    expect(screen.getByRole("alert")).toHaveTextContent(
      "You're offline. Connect to a network to sign in.",
    );
    expect(screen.getByRole("button", { name: "Sign in" })).toBeDisabled();
    expect(bodies).toEqual([]);

    goOffline(false);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Sign in" }));
    await vi.waitFor(() => expect(onSignedIn).toHaveBeenCalledOnce());
  });

  it("says when the browser kept no session cookie after a sign-in", async () => {
    const user = userEvent.setup();
    answerLogin(() => new HttpResponse(null, { status: 200 }));
    const onSignedIn = renderForm();

    await signIn(user);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Signed in, but the browser stored no session cookie.",
    );
    expect(onSignedIn).not.toHaveBeenCalled();
  });

  it("shows the server's message for another refusal", async () => {
    const user = userEvent.setup();
    answerLogin(() => apiError(400, "bad_request", "username is required"));
    renderForm();

    await signIn(user);

    expect(await screen.findByRole("alert")).toHaveTextContent("username is required");
  });

  it("shows a failure its screen found after the sign-in", () => {
    renderForm({ failure: "We couldn't confirm your session after sign-in." });

    expect(screen.getByRole("alert")).toHaveTextContent(
      "We couldn't confirm your session after sign-in.",
    );
  });

  it("asks for the setup token and creates the admin on first run", async () => {
    const user = userEvent.setup();
    let body: unknown = null;
    server.use(
      http.post("/api/bootstrap", async ({ request }) => {
        body = await request.json();
        return new HttpResponse(null, { status: 201 });
      }),
    );
    const onSignedIn = renderForm({ setup: true });
    setCsrfCookie();

    await user.type(screen.getByLabelText("Username"), "root");
    await user.type(screen.getByLabelText("Password"), "s3cret");
    await user.type(screen.getByLabelText("Setup token"), "boot-tok");
    await user.click(screen.getByRole("button", { name: "Create admin" }));

    await vi.waitFor(() => expect(onSignedIn).toHaveBeenCalledOnce());
    expect(body).toEqual({ username: "root", password: "s3cret", token: "boot-tok" });
    expect(screen.getByLabelText("Password")).toHaveAttribute("autocomplete", "new-password");
  });
});

describe("SignInUnreachable", () => {
  it("says cider can't be reached and offers Try again", async () => {
    const user = userEvent.setup();
    const onRetry = vi.fn();
    renderWithProviders(
      <SignInScreen heading="Sign in to cider">
        <SignInUnreachable onRetry={onRetry} />
      </SignInScreen>,
    );

    expect(screen.getByRole("alert")).toHaveTextContent(
      "Can't reach cider. The server isn't responding.",
    );
    await user.click(within(screen.getByRole("main")).getByRole("button", { name: "Try again" }));
    expect(onRetry).toHaveBeenCalledOnce();
  });
});
