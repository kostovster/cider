import { afterEach, describe, expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { focusManager, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";

import { createAppQueryClient } from "@/lib/queryClient";
import { invalidateLibrary } from "@/lib/ws";
import { usePlexLink, usePortalPlexLink } from "@/hooks/usePlexLink";
import { PLEX_LISTING, servePlexLink } from "@/test/plex";

const MOVIE = "/api/movies/7";
const NOT_YET = { kind: "not_listed_yet" } as const;

// The app's own client, so its retry and focus defaults hold as they do for a user.
function open(onDisk = true) {
  const queryClient = createAppQueryClient();
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  );
  const page = (held: boolean) =>
    renderHook(({ onDisk }: { onDisk: boolean }) => usePlexLink({ kind: "movie", id: 7, onDisk }), {
      wrapper,
      initialProps: { onDisk: held },
    });
  return { queryClient, wrapper, page, ...page(onDisk) };
}

async function pass(ms: number): Promise<void> {
  await act(() => vi.advanceTimersByTimeAsync(ms));
}

describe("usePlexLink", () => {
  afterEach(() => {
    focusManager.setFocused(undefined);
    vi.useRealTimers();
  });

  it("asks nothing for a title with nothing on disk, and at once when its first file lands", async () => {
    vi.useFakeTimers();
    const plex = servePlexLink(MOVIE, PLEX_LISTING);
    const { result, rerender } = open(false);

    await pass(120_000);
    expect(plex.asked).toBe(0);
    expect(result.current).toBeNull();

    rerender({ onDisk: true });
    await pass(10);
    expect(plex.asked).toBe(1);
    expect(result.current).toEqual(PLEX_LISTING);
  });

  it("has no link once the last file is deleted, and asks anew for the next one", async () => {
    vi.useFakeTimers();
    const plex = servePlexLink(MOVIE, PLEX_LISTING, NOT_YET);
    const { result, rerender } = open();
    await pass(10);
    expect(result.current).toEqual(PLEX_LISTING);

    rerender({ onDisk: false });
    expect(result.current).toBeNull();
    await pass(120_000);
    expect(plex.asked).toBe(1);

    rerender({ onDisk: true });
    await pass(10);
    expect(plex.asked).toBe(2);
    expect(result.current).toBeNull();
  });

  it("asks every 30 s while Plex may still scan for the title, and no more once it lists it", async () => {
    vi.useFakeTimers();
    const plex = servePlexLink(MOVIE, NOT_YET, NOT_YET, PLEX_LISTING);
    const { result } = open();
    await pass(10);
    expect(plex.asked).toBe(1);

    await pass(29_000);
    expect(plex.asked).toBe(1);
    await pass(2_000);
    expect(plex.asked).toBe(2);
    expect(result.current).toBeNull();

    await pass(30_000);
    expect(result.current).toEqual(PLEX_LISTING);
    await pass(600_000);
    expect(plex.asked).toBe(3);
  });

  it.each([
    { when: "Plex fails", answers: [502] },
    { when: "no Plex is connected", answers: [{ kind: "not_connected" } as const] },
    { when: "Plex does not list the title", answers: [{ kind: "not_listed" } as const] },
    {
      when: "Plex has had its time to scan for the title",
      answers: [NOT_YET, NOT_YET, { kind: "not_listed" } as const],
    },
    { when: "Plex fails after it did not list the title", answers: [NOT_YET, 502] },
  ])("does not ask again when $when, until the page is opened anew", async ({ answers }) => {
    vi.useFakeTimers();
    const plex = servePlexLink(MOVIE, ...answers);
    const { result, unmount, page } = open();

    await pass(600_000);
    expect(plex.asked).toBe(answers.length);
    expect(result.current).toBeNull();

    unmount();
    page(true);
    await pass(10);
    expect(plex.asked).toBe(answers.length + 1);
  });

  it("asks nothing more while a busy import re-reads the open page", async () => {
    vi.useFakeTimers();
    const plex = servePlexLink(MOVIE, PLEX_LISTING);
    const waiting = servePlexLink("/api/movies/8", NOT_YET);
    const { queryClient, wrapper } = open();
    renderHook(() => usePlexLink({ kind: "movie", id: 8, onDisk: true }), { wrapper });
    await pass(10);

    for (let frame = 0; frame < 50; frame += 1) {
      await act(() => invalidateLibrary(queryClient, "movies"));
      await pass(500);
    }

    expect([plex.asked, waiting.asked]).toEqual([1, 1]);
  });

  it("asks nothing when the window regains focus", async () => {
    vi.useFakeTimers();
    const plex = servePlexLink(MOVIE, PLEX_LISTING);
    open();
    await pass(10);

    act(() => focusManager.setFocused(false));
    await pass(120_000);
    act(() => focusManager.setFocused(true));
    await pass(10);

    expect(plex.asked).toBe(1);
  });

  it("shows a page gone back to its link at once, while it asks again", async () => {
    vi.useFakeTimers();
    const plex = servePlexLink(MOVIE, PLEX_LISTING);
    const { unmount, page } = open();
    await pass(10);
    unmount();
    await pass(60_000);

    const back = page(true);
    expect(back.result.current).toEqual(PLEX_LISTING);
    await pass(10);
    expect(plex.asked).toBe(2);
  });

  it("asks for a portal title by its provider's id", async () => {
    vi.useFakeTimers();
    const plex = servePlexLink("/api/request/browse/series/81189", PLEX_LISTING);
    const { wrapper } = open(false);
    const { result } = renderHook(
      () => usePortalPlexLink({ kind: "series", id: 81189, onDisk: true }),
      { wrapper },
    );

    await pass(10);

    expect(result.current).toEqual(PLEX_LISTING);
    expect(plex.asked).toBe(1);
  });
});
