import { describe, expect, it } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, useBlocker } from "react-router";
import { http, HttpResponse, ws } from "msw";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeIdentity } from "@/test/fixtures";
import { Location } from "@/test/where";
import { App } from "@/App";

const queueSocket = ws.link(/\/ws$/);

function BlockingPage() {
  const blocker = useBlocker(true);
  return (
    <>
      <Link to="/elsewhere">Leave</Link>
      <p data-testid="blocker-state">{blocker.state}</p>
      {blocker.state === "blocked" ? (
        <button type="button" onClick={() => blocker.proceed()}>
          Leave anyway
        </button>
      ) : null}
    </>
  );
}

describe("renderWithProviders", () => {
  it("mounts the tree in a data router, so useBlocker holds a navigation", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <BlockingPage />
        <Location />
      </>,
      ["/start"],
    );

    await user.click(screen.getByRole("link", { name: "Leave" }));

    await waitFor(() => expect(screen.getByTestId("blocker-state").textContent).toBe("blocked"));
    expect(screen.getByTestId("location")).toHaveTextContent("/start");

    await user.click(screen.getByRole("button", { name: "Leave anyway" }));

    await waitFor(() => expect(screen.getByTestId("location")).toHaveTextContent("/elsewhere"));
  });

  it.each([
    ["/", "/admin"],
    ["/admin/settings/indexers", "/admin/settings/sources#indexers"],
    ["/admin/settings/nope", "/admin/settings"],
  ])("keeps App's redirect from %s to %s under the splat root", async (from, to) => {
    server.use(
      http.get("/api/me", () => HttpResponse.json(makeIdentity())),
      queueSocket.addEventListener("connection", () => {}),
      // Every page request stays pending: the redirect is the assertion, not
      // the landed page's render.
      http.get("/api/*", () => new Promise<never>(() => {})),
    );

    renderWithProviders(
      <>
        <App />
        <Location />
      </>,
      [from],
    );

    await waitFor(() => expect(screen.getByTestId("location").textContent).toBe(to));
  });
});
