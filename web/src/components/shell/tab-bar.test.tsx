import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Film, Inbox } from "lucide-react";

import { TabBar } from "@/components/shell/tab-bar";
import { renderWithProviders } from "@/test/render";
import { Location } from "@/test/where";

function renderBar(entry: string) {
  renderWithProviders(
    <>
      <TabBar
        tabs={[
          { to: "/movies", label: "Movies", icon: Film, badge: 0, current: true },
          { to: "/requests", label: "Requests", icon: Inbox, badge: 3, current: false },
        ]}
      />
      <Location />
    </>,
    [entry],
  );
  return userEvent.setup();
}

function address(): string | null {
  return screen.getByTestId("location").textContent;
}

function reduceMotion(reduce: boolean): void {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === "(prefers-reduced-motion: reduce)" && reduce,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  }));
}

describe("TabBar", () => {
  const scrollTo = vi.fn();

  beforeEach(() => {
    scrollTo.mockReset();
    vi.stubGlobal("scrollTo", scrollTo);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it.each([
    { reduce: false, behavior: "smooth" },
    { reduce: true, behavior: "auto" },
  ])(
    "scrolls the list it is on to its top and keeps its lens: reduced motion $reduce",
    async ({ reduce, behavior }) => {
      reduceMotion(reduce);
      const user = renderBar("/movies?lens=missing&q=star");
      await user.click(screen.getByRole("link", { name: "Movies" }));

      expect(address()).toBe("/movies?lens=missing&q=star");
      expect(scrollTo.mock.calls).toEqual([[{ top: 0, behavior }]]);
    },
  );

  it("opens the list from a title page", async () => {
    const user = renderBar("/movies/7");
    await user.click(screen.getByRole("link", { name: "Movies" }));

    expect(address()).toBe("/movies");
    expect(scrollTo.mock.calls).toEqual([[0, 0]]);
  });

  it("counts what a tab carries, and nothing at 0", () => {
    renderBar("/movies");
    expect(screen.getByRole("link", { name: "Movies" })).toHaveTextContent(/^Movies$/);
    expect(screen.getByRole("link", { name: /Requests/ })).toHaveTextContent(/^Requests3$/);
  });
});
