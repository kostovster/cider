import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { ErrorBoundary } from "@/components/ErrorBoundary";

function Boom(): never {
  throw new Error("render exploded");
}

function crashAt(pathname: string) {
  const reload = vi.fn();
  const assign = vi.fn();
  vi.stubGlobal("location", { ...window.location, pathname, reload, assign });
  render(
    <ErrorBoundary>
      <Boom />
    </ErrorBoundary>,
  );
  return { reload, assign };
}

describe("ErrorBoundary", () => {
  beforeEach(() => {
    vi.spyOn(console, "error").mockImplementation(() => {});
  });
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("says that the page stopped working instead of going blank when a child throws", () => {
    crashAt("/admin/movies");

    expect(screen.getByRole("alert")).toHaveTextContent(
      /^This page stopped working\.ReloadGo to Home$/,
    );
    expect(console.error).toHaveBeenCalled();
  });

  it("renders children unchanged when nothing throws", () => {
    render(
      <ErrorBoundary>
        <p>healthy content</p>
      </ErrorBoundary>,
    );

    expect(screen.getByText("healthy content")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("reloads the page when Reload is clicked", async () => {
    const { reload } = crashAt("/admin/movies");

    await userEvent.setup().click(screen.getByRole("button", { name: "Reload" }));

    // A re-render alone repeats the failure (a stale chunk stays stale), so Reload loads the page again.
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["/admin/movies", "Go to Home", "/admin"],
    ["/request/me", "Go to Browse", "/request/browse"],
  ])("leaves a page that keeps breaking: from %s, %s", async (pathname, name, target) => {
    const { assign } = crashAt(pathname);

    await userEvent.setup().click(screen.getByRole("button", { name }));

    expect(assign).toHaveBeenCalledExactlyOnceWith(target);
  });
});
