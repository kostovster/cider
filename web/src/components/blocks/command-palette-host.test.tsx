import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";

import { ErrorBoundary } from "@/components/ErrorBoundary";

// The palette chunk fails to load, as an old chunk name does once a deploy has replaced it.
vi.mock("@/components/blocks/command-palette", () => {
  throw new Error("Failed to fetch dynamically imported module");
});

const RELOAD_WINDOW_MS = 10_000;

// One page load: fresh modules, so the lazy palette loads its chunk again.
async function openPaletteOnAFreshPage(): Promise<void> {
  vi.resetModules();
  const { CommandPaletteHost } = await import("@/components/blocks/command-palette-host");
  const { useUiStore } = await import("@/store");
  useUiStore.getState().setCommandPaletteOpen(true);
  render(
    <ErrorBoundary>
      <CommandPaletteHost />
    </ErrorBoundary>,
  );
}

describe("CommandPaletteHost on a stale chunk", () => {
  const reload = vi.fn();

  beforeEach(() => {
    sessionStorage.clear();
    reload.mockReset();
    vi.stubGlobal("location", { ...window.location, reload });
    vi.spyOn(console, "error").mockImplementation(() => {});
  });

  afterEach(() => {
    sessionStorage.clear();
  });

  it("reloads the page once when the palette's chunk fails to load", async () => {
    await openPaletteOnAFreshPage();

    await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows the error screen when the chunk still fails right after that reload", async () => {
    await openPaletteOnAFreshPage();
    await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));

    await openPaletteOnAFreshPage();

    expect(await screen.findByRole("alert")).toHaveTextContent("This page stopped working.");
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("reloads again for a stale chunk long after the last reload", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    await openPaletteOnAFreshPage();
    await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));

    vi.setSystemTime(Date.now() + RELOAD_WINDOW_MS + 1);
    await openPaletteOnAFreshPage();

    await waitFor(() => expect(reload).toHaveBeenCalledTimes(2));
  });
});
