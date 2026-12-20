import { afterEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Route, Routes, useLocation } from "react-router";
import { http, HttpResponse } from "msw";

import { Toaster } from "sonner";

import { Account, AccountPassword } from "@/routes/admin/settings/sections/Account";
import { formatUnixDayMonth } from "@/lib/format";
import { useUiStore } from "@/store";
import { apiError, makeIdentity } from "@/test/fixtures";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { makeSessionsMockup } from "@/test/settings";

const NOW = new Date();
const SESSIONS = makeSessionsMockup(NOW);
const [CURRENT, CHROME, MAC] = SESSIONS;

function Where() {
  const { pathname, hash } = useLocation();
  return <output aria-label="Location">{`${pathname}${hash}`}</output>;
}

function serve(sessions = SESSIONS) {
  server.use(
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
    http.get("/api/me/sessions", () => HttpResponse.json(sessions)),
  );
}

function renderAccount(entry = "/admin/settings/account") {
  return renderWithProviders(
    <>
      <Routes>
        <Route path="/admin/settings/account" element={<Account />} />
        <Route path="/admin/settings/account/password" element={<AccountPassword />} />
        <Route path="/admin" element={<p>Admin login</p>} />
      </Routes>
      <Where />
      <Toaster />
    </>,
    [entry],
  );
}

function sessionsGroup(): HTMLElement {
  return screen.getByRole("region", { name: /^Sessions/ });
}

async function sessionsLoaded(): Promise<void> {
  await within(await screen.findByRole("region", { name: /^Sessions/ })).findByText(
    "Safari on iPhone",
  );
}

function sessionRow(name: string): HTMLElement {
  const title = within(sessionsGroup()).getByText(name);
  const element = title.closest('[data-slot="settings-row"]');
  if (!(element instanceof HTMLElement)) throw new Error(`no row holds ${name}`);
  return element;
}

const expires = (unix: number) => `expires ${formatUnixDayMonth(unix)}`;

afterEach(() => {
  useUiStore.getState().setTheme("system");
});

describe("Settings › Account from lg", () => {
  it("shows the username and the role", async () => {
    stubDesktop();
    serve();
    renderAccount();

    const profile = await screen.findByRole("region", { name: "Profile" });
    expect(within(profile).getByText("owner")).toBeInTheDocument();
    expect(within(profile).getByText("Admin")).toBeInTheDocument();
    expect(within(profile).queryByText("Username")).toBeNull();
    expect(within(profile).getByRole("region", { name: "Appearance" })).toHaveAttribute(
      "id",
      "appearance",
    );
  });

  it("switches the theme from the Appearance row", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serve();
    renderAccount();

    const appearance = await screen.findByRole("region", { name: "Appearance" });
    await user.click(within(appearance).getByRole("radio", { name: "Dark" }));

    expect(useUiStore.getState().theme).toBe("dark");
  });

  it("lists the sessions as served, this device first, each with when it was used and when it ends", async () => {
    stubDesktop();
    serve();
    renderAccount();

    expect(await screen.findByRole("heading", { name: "Sessions 3" })).toBeInTheDocument();
    await sessionsLoaded();
    const rows = [CURRENT, CHROME, MAC].map((session, i) => {
      if (!session) throw new Error(`the mockup has session ${i}`);
      return session;
    });
    expect(
      ["Safari on iPhone", "Chrome on Linux", "Safari on Mac"].map(
        (name) => sessionRow(name).querySelector(".text-small")?.textContent,
      ),
    ).toEqual([
      `Active now · ${expires(rows[0]?.expires_at ?? 0)}`,
      `Today 09:12 · ${expires(rows[1]?.expires_at ?? 0)}`,
      `${formatUnixDayMonth(rows[2]?.last_seen_at ?? 0)} · ${expires(rows[2]?.expires_at ?? 0)}`,
    ]);
    expect(within(sessionRow("Safari on iPhone")).getByText("This device")).toBeInTheDocument();
    expect(within(sessionRow("Chrome on Linux")).queryByText("This device")).toBeNull();
  });

  it("offers one Sign out everywhere and no Sign out on any row", async () => {
    stubDesktop();
    serve();
    renderAccount();

    await sessionsLoaded();
    const group = sessionsGroup();
    const button = within(group).getByRole("button", { name: "Sign out everywhere" });
    expect(button).toHaveAttribute("data-variant", "outline");
    expect(within(group).getAllByRole("button", { name: /^Sign out/ })).toEqual([button]);
    for (const name of ["Safari on iPhone", "Chrome on Linux", "Safari on Mac"]) {
      expect(within(sessionRow(name)).queryByRole("button"), `${name} has no button`).toBeNull();
    }
  });

  it("Sign out everywhere ends the other sessions, then this one, and opens the sign-in", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serve();
    const calls: string[] = [];
    let answerOthers: () => void = () => {};
    const othersHeld = new Promise<void>((resolve) => {
      answerOthers = resolve;
    });
    server.use(
      http.post("/api/me/sessions/sign-out-others", async () => {
        calls.push("sign-out-others");
        await othersHeld;
        return new HttpResponse(null, { status: 204 });
      }),
      http.post("/api/logout", () => {
        calls.push("logout");
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderAccount();

    await sessionsLoaded();
    await user.click(screen.getByRole("button", { name: "Sign out everywhere" }));
    const running = await screen.findByRole("button", { name: "Signing out…" });
    expect(running).toBeDisabled();
    answerOthers();

    await waitFor(() => expect(screen.getByLabelText("Location")).toHaveTextContent(/^\/admin$/));
    expect(calls).toEqual(["sign-out-others", "logout"]);
    expect(await screen.findByText("Signed out everywhere")).toBeVisible();
  });

  it("a refused Sign out everywhere says why under the list and keeps this session", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serve();
    let loggedOut = 0;
    server.use(
      http.post("/api/me/sessions/sign-out-others", () =>
        apiError(500, "internal", "database is locked"),
      ),
      http.post("/api/logout", () => {
        loggedOut += 1;
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderAccount();

    await sessionsLoaded();
    await user.click(screen.getByRole("button", { name: "Sign out everywhere" }));

    expect(await within(sessionsGroup()).findByRole("alert")).toHaveTextContent(
      "database is locked",
    );
    expect(screen.getByRole("button", { name: "Sign out everywhere" })).toBeEnabled();
    expect(screen.getByLabelText("Location")).toHaveTextContent("/admin/settings/account");
    expect(screen.queryByText("Signed out everywhere")).toBeNull();
    expect(loggedOut).toBe(0);
  });

  it("never claims every session ended when this session's logout is refused", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serve();
    let loggedOut = 0;
    let live = SESSIONS;
    server.use(
      http.get("/api/me/sessions", () => HttpResponse.json(live)),
      http.post("/api/me/sessions/sign-out-others", () => {
        live = SESSIONS.filter((session) => session.current);
        return new HttpResponse(null, { status: 204 });
      }),
      http.post("/api/logout", () => {
        loggedOut += 1;
        return apiError(500, "internal", "database is locked");
      }),
    );
    renderAccount();

    await sessionsLoaded();
    await user.click(screen.getByRole("button", { name: "Sign out everywhere" }));
    await waitFor(() => expect(loggedOut).toBe(1));

    expect(
      screen.queryByText("Signed out everywhere"),
      "no success while this session lives",
    ).toBeNull();
    expect(await within(sessionsGroup()).findByRole("alert")).toHaveTextContent(
      "The other sessions are signed out, but this one is still signed in.",
    );
    expect(screen.queryByText("Signed out everywhere")).toBeNull();
    expect(screen.getByLabelText("Location")).toHaveTextContent("/admin/settings/account");
    expect(screen.getByRole("button", { name: "Sign out everywhere" })).toBeEnabled();
    await waitFor(() => expect(within(sessionsGroup()).queryByText("Chrome on Linux")).toBeNull());
    expect(within(sessionsGroup()).getByText("Safari on iPhone")).toBeInTheDocument();
    expect(within(sessionsGroup()).queryByText("Safari on Mac")).toBeNull();
  });

  it("offers Sign out everywhere with only this session signed in", async () => {
    stubDesktop();
    serve(SESSIONS.filter((session) => session.current));
    renderAccount();

    await sessionsLoaded();
    expect(screen.getByRole("button", { name: "Sign out everywhere" })).toBeEnabled();
  });

  it("keeps the password behind Change, which opens the three fields in place", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serve();
    renderAccount();

    const password = await screen.findByRole("region", { name: "Password" });
    expect(
      within(password).getByText("Changing it signs you out on every device."),
    ).toBeInTheDocument();
    expect(within(password).queryByLabelText("Current password")).toBeNull();

    await user.click(within(password).getByRole("button", { name: "Change Password" }));

    for (const label of ["Current password", "New password", "Confirm new password"]) {
      expect(within(password).getByLabelText(label)).toBeInTheDocument();
    }
    expect(within(password).getByRole("button", { name: "Change password" })).toHaveAttribute(
      "data-variant",
      "default",
    );
    expect(within(password).getByRole("button", { name: "Close Password" })).toBeInTheDocument();
  });

  it("asks before Cancel drops a half-typed password, and closes a clean one at once", async () => {
    const user = userEvent.setup();
    stubDesktop();
    serve();
    renderAccount();

    const password = await screen.findByRole("region", { name: "Password" });
    await user.click(within(password).getByRole("button", { name: "Change Password" }));
    await user.type(within(password).getByLabelText("Current password"), "old");
    await user.click(within(password).getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    await waitFor(() => expect(within(password).queryByLabelText("Current password")).toBeNull());
    await user.click(within(password).getByRole("button", { name: "Change Password" }));
    await user.click(within(password).getByRole("button", { name: "Cancel" }));
    expect(within(password).queryByLabelText("Current password")).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("opens the password fields on a link to #password", async () => {
    stubDesktop();
    serve();
    renderAccount("/admin/settings/account#password");

    const password = await screen.findByRole("region", { name: "Password" });
    expect(within(password).getByLabelText("Current password")).toBeInTheDocument();
  });

  it("sends the phone's password page back to the form on Account", async () => {
    stubDesktop();
    serve();
    renderAccount("/admin/settings/account/password");

    await waitFor(() =>
      expect(screen.getByLabelText("Location")).toHaveTextContent(
        "/admin/settings/account#password",
      ),
    );
  });

  it("shows a failed sessions read with Retry, keeping the rest of the page", async () => {
    stubDesktop();
    serve();
    server.use(http.get("/api/me/sessions", () => apiError(500, "internal", "db")));
    renderAccount();

    expect(
      await within(await screen.findByRole("region", { name: /^Sessions/ })).findByRole("button", {
        name: /retry/i,
      }),
    ).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Password" })).toBeInTheDocument();
  });
});

describe("Settings › Account below lg", () => {
  it("words each session's line as the phone draws it", async () => {
    serve();
    renderAccount();

    await within(await screen.findByRole("region", { name: /^Sessions/ })).findByText(
      "Safari on iPhone",
    );
    expect(sessionRow("Safari on iPhone").querySelector(".text-small")?.textContent).toBe(
      `This device · ${expires(CURRENT?.expires_at ?? 0)}`,
    );
    expect(sessionRow("Chrome on Linux").querySelector(".text-small")?.textContent).toBe(
      `Today 09:12 · ${expires(CHROME?.expires_at ?? 0)}`,
    );
    expect(
      within(sessionRow("Safari on iPhone")).queryByText("This device", { selector: "span" }),
    ).toBeNull();
  });

  it("ends the sessions card with Sign out everywhere and offers no Sign out on any row", async () => {
    serve();
    renderAccount();

    await sessionsLoaded();
    const group = sessionsGroup();
    const button = within(group).getByRole("button", { name: "Sign out everywhere" });
    expect(within(group).getAllByRole("button")).toEqual([button]);
    expect(button).toHaveClass("min-h-14", "text-link");
  });

  it("pushes Change password to a page of its own", async () => {
    const user = userEvent.setup();
    serve();
    renderAccount();

    const password = await screen.findByRole("region", { name: "Password" });
    expect(within(password).queryByLabelText("Current password")).toBeNull();
    const link = within(password).getByRole("link", { name: /^Change password/ });
    expect(link).toHaveTextContent("Signs you out everywhere");
    await user.click(link);

    expect(await screen.findByRole("heading", { level: 1, name: "Change password" })).toBeVisible();
    expect(screen.getByRole("link", { name: "Account" })).toHaveAttribute(
      "href",
      "/admin/settings/account",
    );
    expect(screen.getByLabelText("Current password")).toBeInTheDocument();
  });

  it("signs out after a change on the pushed page", async () => {
    const user = userEvent.setup();
    serve();
    server.use(http.post("/api/me/password", () => new HttpResponse(null, { status: 200 })));
    renderAccount("/admin/settings/account/password");

    await user.type(await screen.findByLabelText("Current password"), "old");
    await user.type(screen.getByLabelText("New password"), "new");
    await user.type(screen.getByLabelText("Confirm new password"), "new");
    await user.click(screen.getByRole("button", { name: "Change password" }));

    expect(await screen.findByText("Password changed. Please sign in again.")).toBeVisible();
    await waitFor(() => expect(screen.getByLabelText("Location")).toHaveTextContent(/^\/admin$/));
  });
});
