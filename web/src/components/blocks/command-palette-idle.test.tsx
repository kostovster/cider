import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";

import { CommandPaletteHost } from "@/components/blocks/command-palette-host";
import { useUiStore } from "@/store";

const chunk = vi.hoisted(() => ({ loads: 0 }));

vi.mock("@/components/blocks/command-palette/palette", () => {
  chunk.loads += 1;
  return { CommandPalette: () => <p>The palette is mounted</p> };
});

describe("CommandPaletteHost on an idle page", () => {
  let runIdle: () => void = () => undefined;
  const cancel = vi.fn();

  beforeEach(() => {
    vi.stubGlobal("requestIdleCallback", (run: () => void) => {
      runIdle = run;
      return 7;
    });
    vi.stubGlobal("cancelIdleCallback", cancel);
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    useUiStore.getState().setCommandPaletteOpen(false);
  });

  it("holds the closed palette ready once the page is idle", async () => {
    render(<CommandPaletteHost />);
    expect(chunk.loads).toBe(0);

    act(() => runIdle());

    expect(await screen.findByText("The palette is mounted")).toBeInTheDocument();
    expect(useUiStore.getState().commandPaletteOpen).toBe(false);
  });

  it("drops the idle load of a page that is gone", () => {
    render(<CommandPaletteHost />).unmount();
    expect(cancel).toHaveBeenCalledWith(7);
  });
});
