import { afterEach, describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";

import { ErrorBoundary } from "@/components/ErrorBoundary";
import { lazyPart, onceIdle, useLazyPart, type LazyPart } from "@/lib/lazyPart";

function Settings() {
  return <p>The settings</p>;
}

function Page({ part, wanted = true }: { part: LazyPart<object>; wanted?: boolean }) {
  const Part = useLazyPart(part, wanted);
  return Part === null ? <p>On its way</p> : <Part />;
}

describe("a lazy part", () => {
  it("is drawn once its file came, with the page's own placeholder until then", async () => {
    let arrive: () => void = () => undefined;
    const part = lazyPart(
      () => new Promise<typeof Settings>((resolve) => (arrive = () => resolve(Settings))),
    );
    render(<Page part={part} />);
    expect(screen.getByText("On its way")).toBeInTheDocument();

    arrive();

    expect(await screen.findByText("The settings")).toBeInTheDocument();
    expect(screen.queryByText("On its way")).not.toBeInTheDocument();
  });

  it("is drawn at once when it was loaded ahead, with no placeholder", async () => {
    const part = lazyPart(async () => Settings);
    expect(await part.loadAhead()).toBe(true);

    render(<Page part={part} />);

    expect(screen.getByText("The settings")).toBeInTheDocument();
  });

  it("is not fetched until the page wants it", async () => {
    const load = vi.fn(async () => Settings);
    const part = lazyPart(load);
    const { rerender } = render(<Page part={part} wanted={false} />);
    expect(load).not.toHaveBeenCalled();

    rerender(<Page part={part} />);

    expect(await screen.findByText("The settings")).toBeInTheDocument();
  });

  it("is fetched again when the page opens it after a load ahead failed", async () => {
    const load = vi
      .fn(async () => Settings)
      .mockRejectedValueOnce(new Error("Failed to fetch dynamically imported module"));
    const part = lazyPart(load);
    expect(await part.loadAhead()).toBe(false);

    render(<Page part={part} />);

    expect(await screen.findByText("The settings")).toBeInTheDocument();
  });

  it("leaves the page to its error screen when the file cannot be had", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const part = lazyPart(async (): Promise<typeof Settings> => {
      throw new Error("Failed to fetch dynamically imported module");
    });
    render(
      <ErrorBoundary>
        <Page part={part} />
      </ErrorBoundary>,
    );

    expect(await screen.findByRole("alert")).toHaveTextContent("This page stopped working.");
  });
});

describe("onceIdle in a browser with no idle callback", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("runs after two seconds, unless it is called off", () => {
    vi.useFakeTimers();
    vi.stubGlobal("requestIdleCallback", undefined);
    const kept = vi.fn();
    const calledOff = vi.fn();
    onceIdle(kept);
    onceIdle(calledOff)();

    vi.advanceTimersByTime(1_999);
    expect(kept).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);

    expect(kept).toHaveBeenCalledTimes(1);
    expect(calledOff).not.toHaveBeenCalled();
  });
});
