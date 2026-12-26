import { describe, expect, it, beforeEach, vi } from "vitest";

import { createUiStore, useUiStore } from "@/store";

describe("ui store", () => {
  beforeEach(() => {
    localStorage.clear();
    useUiStore.setState({ theme: "system", commandPaletteOpen: false }, false);
  });

  it("starts with the palette closed", () => {
    expect(useUiStore.getState().commandPaletteOpen).toBe(false);
  });

  it("toggles the palette open, then closed", () => {
    useUiStore.getState().toggleCommandPalette();
    expect(useUiStore.getState().commandPaletteOpen).toBe(true);

    useUiStore.getState().toggleCommandPalette();
    expect(useUiStore.getState().commandPaletteOpen).toBe(false);
  });

  it("persists only the theme under cider.ui (transient slices excluded)", () => {
    useUiStore.getState().setTheme("dark");
    useUiStore.getState().setCommandPaletteOpen(true);

    const raw = localStorage.getItem("cider.ui");
    expect(raw).not.toBeNull();
    const persisted = JSON.parse(raw as string) as {
      state: Record<string, unknown>;
    };

    expect(Object.keys(persisted.state)).toEqual(["theme"]);
    expect(persisted.state["theme"]).toBe("dark");
  });

  it("survives a reload — a fresh persisted store hydrates the theme", () => {
    useUiStore.getState().setTheme("dark");
    useUiStore.getState().setCommandPaletteOpen(true);

    // Model a page reload: a fresh store reads `cider.ui` from storage and
    // merges it over the slice defaults.
    const state = createUiStore().getState();
    expect(state.theme).toBe("dark");
    // Transient slices reset on reload — the open palette is not restored.
    expect(state.commandPaletteOpen).toBe(false);
  });

  it("follows the system's colours only while no theme is chosen", () => {
    const system = Object.assign(new EventTarget(), { matches: false });
    vi.stubGlobal("matchMedia", () => system);
    const turn = (matches: boolean) =>
      system.dispatchEvent(Object.assign(new Event("change"), { matches }));
    const store = createUiStore();
    const { classList } = document.documentElement;

    turn(true);
    expect(store.getState().systemDark).toBe(true);
    expect(classList.contains("dark")).toBe(true);

    store.getState().setTheme("light");
    turn(false);
    turn(true);
    expect(store.getState().systemDark).toBe(true);
    expect(classList.contains("dark")).toBe(false);
  });
});
