import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";

import { ErrorBoundary } from "@/components/ErrorBoundary";
import { readyAnswering } from "@/test/server";

// The palette chunk fails to load, as an old chunk name does once a deploy has replaced it.
vi.mock("@/components/blocks/command-palette", () => {
  throw new Error("Failed to fetch dynamically imported module");
});

// One page load: fresh modules, so the lazy palette loads its chunk again.
async function openPaletteOnAFreshPage(): Promise<void> {
  vi.resetModules();
  const { notePageLoad } = await import("@/lib/restart");
  notePageLoad();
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
    reload.mockReset();
    vi.stubGlobal("location", { ...window.location, reload });
    vi.spyOn(console, "error").mockImplementation(() => {});
  });

  it("reloads a page loaded before cider was updated, with no error screen", async () => {
    readyAnswering("before", "after");

    await openPaletteOnAFreshPage();

    await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows the error screen when the chunk still fails after that reload", async () => {
    readyAnswering("before", "after");
    await openPaletteOnAFreshPage();
    await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));

    await openPaletteOnAFreshPage();

    expect(await screen.findByRole("alert")).toHaveTextContent("This page stopped working.");
    expect(reload).toHaveBeenCalledTimes(1);
  });
});
