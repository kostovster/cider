import { useEffect, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor } from "@testing-library/react";
import { useQuery } from "@tanstack/react-query";
import userEvent from "@testing-library/user-event";
import { Link, useNavigate } from "react-router";
import { Toaster } from "sonner";

import { useAnchorHighlight } from "@/hooks/useAnchorHighlight";
import { renderWithProviders } from "@/test/render";

function Page({ lateMs }: { lateMs?: number }) {
  useAnchorHighlight();
  const [showLate, setShowLate] = useState(false);
  useEffect(() => {
    if (lateMs === undefined) {
      return;
    }
    const timer = setTimeout(() => setShowLate(true), lateMs);
    return () => clearTimeout(timer);
  }, [lateMs]);
  return (
    <>
      <Link to="#second">Go to second</Link>
      <section id="first" tabIndex={-1} aria-label="First" />
      <section id="second" tabIndex={-1} aria-label="Second" />
      {showLate ? <section id="late" tabIndex={-1} aria-label="Late" /> : null}
      <Toaster />
    </>
  );
}

function GoBack() {
  const navigate = useNavigate();
  return (
    <button type="button" onClick={() => void navigate(-1)}>
      Browser back
    </button>
  );
}

// A page whose card above the target is still loading its data when the target mounts.
function LoadingPage({ load }: { load: () => Promise<string> }) {
  useAnchorHighlight();
  const { data } = useQuery({ queryKey: ["anchor-test"], queryFn: load });
  return (
    <>
      <section aria-label="Loading card">{data ?? "Loading…"}</section>
      <section id="below" tabIndex={-1} aria-label="Below" />
    </>
  );
}

const RETRY_DELAY_MS = 1500;
// A page whose card above the target failed once and waits {@link RETRY_DELAY_MS} to retry.
function RetryingPage({ load }: { load: () => Promise<string> }) {
  useAnchorHighlight();
  const { data } = useQuery({
    queryKey: ["anchor-retry-test"],
    queryFn: load,
    retry: 1,
    retryDelay: RETRY_DELAY_MS,
  });
  return (
    <>
      <section aria-label="Retrying card">{data ?? "Loading…"}</section>
      <section id="below" tabIndex={-1} aria-label="Below" />
    </>
  );
}

function scrolledElements(spy: ReturnType<typeof vi.spyOn>): Element[] {
  return spy.mock.contexts as Element[];
}

// Advances the fake clock by one animation frame (16ms).
function nextFrame(): void {
  act(() => vi.advanceTimersByTime(16));
}

// sonner renders a new toast on a deferred timer of its own, which a fake clock fires 1ms on.
function flushToasts(): void {
  act(() => vi.advanceTimersByTime(1));
}

function preferReducedMotion(): void {
  vi.spyOn(window, "matchMedia").mockImplementation((query: string): MediaQueryList => ({
    matches: query === "(prefers-reduced-motion: reduce)",
    media: query,
    onchange: null,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
    addListener: () => undefined,
    removeListener: () => undefined,
    dispatchEvent: () => false,
  }));
}

describe("useAnchorHighlight", () => {
  let scrollSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    scrollSpy = vi.spyOn(Element.prototype, "scrollIntoView");
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  describe("with fake timers", () => {
    beforeEach(() => {
      vi.useFakeTimers({
        toFake: ["setTimeout", "clearTimeout", "requestAnimationFrame", "cancelAnimationFrame"],
      });
    });

    it("scrolls to, focuses and briefly highlights the hash target", () => {
      const focusSpy = vi.spyOn(HTMLElement.prototype, "focus");
      renderWithProviders(<Page />, ["/settings#first"]);
      nextFrame();
      const first = screen.getByRole("region", { name: "First" });

      expect(scrolledElements(scrollSpy)).toEqual([first]);
      expect(scrollSpy).toHaveBeenCalledWith({ block: "start" });
      expect(first).toHaveFocus();
      expect(focusSpy).toHaveBeenCalledWith({ preventScroll: true });
      expect(first).toHaveAttribute("data-highlighted");

      act(() => vi.advanceTimersByTime(1599));
      expect(first).toHaveAttribute("data-highlighted");
      act(() => vi.advanceTimersByTime(1));
      expect(first).not.toHaveAttribute("data-highlighted");
    });

    it("reveals a target that is already mounted only once the page's data has loaded", async () => {
      let resolveLoad: (value: string) => void = () => undefined;
      const load = () =>
        new Promise<string>((resolve) => {
          resolveLoad = resolve;
        });
      renderWithProviders(<LoadingPage load={load} />, ["/settings#below"]);
      const below = screen.getByRole("region", { name: "Below" });

      act(() => vi.advanceTimersByTime(500));
      expect(scrollSpy).not.toHaveBeenCalled();
      expect(below).not.toHaveFocus();

      await act(async () => resolveLoad("Loaded"));
      act(() => vi.advanceTimersByTime(50));

      expect(screen.getByRole("region", { name: "Loading card" })).toHaveTextContent("Loaded");
      expect(scrolledElements(scrollSpy)).toEqual([below]);
      expect(below).toHaveFocus();
      expect(below).toHaveAttribute("data-highlighted");

      act(() => vi.advanceTimersByTime(2000));
      flushToasts();
      expect(scrollSpy).toHaveBeenCalledTimes(1);
      expect(screen.queryByText("That setting isn't on this page")).not.toBeInTheDocument();
    });

    it("does not wait on a query that failed and is waiting to retry", async () => {
      let rejectLoad: (error: Error) => void = () => undefined;
      const load = () =>
        new Promise<string>((_, reject) => {
          rejectLoad = reject;
        });
      renderWithProviders(<RetryingPage load={load} />, ["/settings#below"]);
      const below = screen.getByRole("region", { name: "Below" });

      act(() => vi.advanceTimersByTime(100));
      expect(scrollSpy, "no reveal while the first attempt is in flight").not.toHaveBeenCalled();

      await act(async () => rejectLoad(new Error("unreachable")));
      act(() => vi.advanceTimersByTime(50));

      expect(
        scrolledElements(scrollSpy),
        "the target scrolls into view during the retry delay, before the 2s deadline",
      ).toEqual([below]);
      expect(below, "the revealed target takes focus").toHaveFocus();
    });

    it("waits for a target that mounts late", () => {
      renderWithProviders(<Page lateMs={900} />, ["/settings#late"]);
      expect(scrollSpy).not.toHaveBeenCalled();

      act(() => vi.advanceTimersByTime(900));
      expect(scrollSpy).not.toHaveBeenCalled();
      act(() => vi.advanceTimersByTime(50));

      const late = screen.getByRole("region", { name: "Late" });
      expect(scrolledElements(scrollSpy)).toEqual([late]);
      expect(late).toHaveFocus();
      expect(late).toHaveAttribute("data-highlighted");

      act(() => vi.advanceTimersByTime(2000));
      flushToasts();
      expect(screen.queryByText("That setting isn't on this page")).not.toBeInTheDocument();
    });

    it("still finds a late target at the deadline when animation frames are paused", () => {
      vi.spyOn(window, "requestAnimationFrame").mockReturnValue(1);
      renderWithProviders(<Page lateMs={900} />, ["/settings#late"]);

      act(() => vi.advanceTimersByTime(1999));
      expect(scrollSpy).not.toHaveBeenCalled();
      act(() => vi.advanceTimersByTime(1));

      const late = screen.getByRole("region", { name: "Late" });
      expect(scrolledElements(scrollSpy)).toEqual([late]);
      expect(late).toHaveFocus();
      expect(late).toHaveAttribute("data-highlighted");
      flushToasts();
      expect(screen.queryByText("That setting isn't on this page")).not.toBeInTheDocument();
    });

    it("skips the highlight under reduced motion", () => {
      preferReducedMotion();
      renderWithProviders(<Page />, ["/settings#first"]);
      nextFrame();
      const first = screen.getByRole("region", { name: "First" });

      expect(scrolledElements(scrollSpy)).toEqual([first]);
      expect(first).toHaveFocus();
      expect(first).not.toHaveAttribute("data-highlighted");
    });

    it("toasts an error and does not scroll when the target never appears", () => {
      renderWithProviders(<Page />, ["/settings#nowhere"]);

      act(() => vi.advanceTimersByTime(1998));
      flushToasts();
      expect(screen.queryByText("That setting isn't on this page")).not.toBeInTheDocument();

      act(() => vi.advanceTimersByTime(1));
      flushToasts();
      expect(screen.getByText("That setting isn't on this page")).toBeInTheDocument();
      expect(scrollSpy).not.toHaveBeenCalled();
    });

    it("does nothing without a hash", () => {
      renderWithProviders(<Page />, ["/settings"]);
      act(() => vi.advanceTimersByTime(2000));
      flushToasts();

      expect(scrollSpy).not.toHaveBeenCalled();
      expect(screen.queryByText("That setting isn't on this page")).not.toBeInTheDocument();
    });
  });

  it("follows an in-page hash change to the new target", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Page />, ["/settings#first"]);

    await user.click(screen.getByRole("link", { name: "Go to second" }));

    const second = screen.getByRole("region", { name: "Second" });
    await waitFor(() => expect(second).toHaveFocus());
    expect(second).toHaveAttribute("data-highlighted");
    expect(screen.getByRole("region", { name: "First" })).not.toHaveAttribute("data-highlighted");
  });

  it("leaves a page gone back to where it was left", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <Page />
        <GoBack />
      </>,
      ["/settings#first"],
    );
    const first = screen.getByRole("region", { name: "First" });
    const second = screen.getByRole("region", { name: "Second" });
    await waitFor(() => expect(first).toHaveFocus());
    await user.click(screen.getByRole("link", { name: "Go to second" }));
    await waitFor(() => expect(second).toHaveFocus());

    await user.click(screen.getByRole("button", { name: "Browser back" }));
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));

    expect(scrolledElements(scrollSpy)).toEqual([first, second]);
  });

  it("targets the anchor again on a repeat navigation to the same hash", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Page />, ["/settings"]);
    const link = screen.getByRole("link", { name: "Go to second" });
    const second = screen.getByRole("region", { name: "Second" });

    await user.click(link);
    await waitFor(() => expect(second).toHaveFocus());
    await user.click(link);

    await waitFor(() => expect(scrolledElements(scrollSpy)).toEqual([second, second]));
    expect(second).toHaveFocus();
  });
});
