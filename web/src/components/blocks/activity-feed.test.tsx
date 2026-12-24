import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import type { TitleDayView } from "@/lib/api";
import { ActivityHistory } from "@/components/blocks/activity-feed";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError, makeTitleDay } from "@/test/fixtures";
import { makeHistoryMockup } from "@/test/mockups/downloads";

const NOW = new Date(2026, 11, 22, 10, 0);
const NEWER = makeTitleDay({ key: "2.1.2", title: "Furiosa" });
const OLDER = makeTitleDay({ key: "1.1.1", title: "Dune" });

beforeEach(() => {
  vi.useFakeTimers({ now: NOW, toFake: ["Date"] });
});

afterEach(() => {
  vi.useRealTimers();
});

function serveDays(items: TitleDayView[]) {
  const asked: string[] = [];
  server.use(
    http.get("/api/activity/days", ({ request }) => {
      asked.push(new URL(request.url).searchParams.toString());
      return HttpResponse.json({ items, nextCursor: null });
    }),
  );
  return asked;
}

function serveTwoPages(older: () => Response) {
  const cursors: (string | null)[] = [];
  server.use(
    http.get("/api/activity/days", ({ request }) => {
      const cursor = new URL(request.url).searchParams.get("cursor");
      cursors.push(cursor);
      return cursor === null ? HttpResponse.json({ items: [NEWER], nextCursor: "2.1.2" }) : older();
    }),
  );
  return cursors;
}

async function rows(): Promise<HTMLElement[]> {
  return within(await screen.findByRole("list", { name: "History" })).getAllByRole("listitem");
}

async function rowTexts(): Promise<string[]> {
  return (await rows()).map((row) => row.textContent);
}

describe("ActivityHistory", () => {
  it("says in plain words how each title's day ended, and on which day", async () => {
    serveDays(makeHistoryMockup(NOW));
    renderWithProviders(<ActivityHistory filter="all" layout="desktop" />);

    expect(await rowTexts()).toEqual([
      "Imported · CASCADE · MONSTER'S CAMP12 tracksToday",
      "Imported · La Fine Équipe · Just a Lil’ Beat, Vol. 116 tracksToday",
      "Still looking · Mr. Scruff · Mr. Scruff2 copies tried, neither had the missing songToday",
      "Still looking · La Fine Équipe · Moral D'Acier1 copy tried, the other person refused the filesToday",
      "Imported · Nightmares on Wax · The EXP Tapes 86–97: Volume 71 song · second try21 Dec",
      "Imported · Tulsa King S4E4 · Square One21 Dec",
      "Imported · The Promised Land · 8 episodes20 Dec",
      "Upgraded · Dune19 Dec",
      "Arrived later · Furney · Every Word2 copies tried, the last transfer broke off19 Dec",
      "Got nothing · Blu · Afrika3 copies tried, they stopped moving18 Dec",
    ]);
  });

  it("colours the word by the outcome and links the title to its page", async () => {
    serveDays(makeHistoryMockup(NOW));
    renderWithProviders(<ActivityHistory filter="all" layout="desktop" />);

    await rows();
    expect(screen.getAllByText("Still looking")[0]).toHaveClass("text-status-missing");
    expect(screen.getByText("Got nothing")).toHaveClass("text-muted-foreground");
    expect(screen.getByText("Arrived later")).toHaveClass("text-muted-foreground");
    expect(screen.getByText("Upgraded")).toHaveClass("text-status-available");
    expect(screen.getByRole("link", { name: "Tulsa King S4E4 · Square One" })).toHaveAttribute(
      "href",
      "/admin/series/36?episode=361",
    );
    expect(screen.getByRole("link", { name: "Mr. Scruff · Mr. Scruff" })).toHaveAttribute(
      "href",
      "/admin/albums/33",
    );
  });

  it.each([
    ["all", "limit=25", "Nothing imported or failed yet"],
    ["imported", "limit=25&show=imported", "Nothing imported yet"],
    ["failed", "limit=25&show=failed", "Nothing failed"],
  ] as const)(
    "asks for the days of %s and says when there are none",
    async (filter, query, empty) => {
      const asked = serveDays([]);
      renderWithProviders(<ActivityHistory filter={filter} layout="phone" />);

      expect(await screen.findByText(empty)).toBeInTheDocument();
      expect(asked).toEqual([query]);
    },
  );

  it("appends the older page under the first when Older is pressed", async () => {
    const user = userEvent.setup();
    const cursors = serveTwoPages(() => HttpResponse.json({ items: [OLDER], nextCursor: null }));
    renderWithProviders(<ActivityHistory filter="all" layout="desktop" />);

    await user.click(await screen.findByRole("button", { name: "Older" }));

    expect(await screen.findByRole("link", { name: "Dune" })).toBeInTheDocument();
    expect(await rowTexts()).toEqual([
      expect.stringContaining("Furiosa"),
      expect.stringContaining("Dune"),
    ]);
    expect(cursors).toEqual([null, "2.1.2"]);
    expect(screen.queryByRole("button", { name: "Older" })).toBeNull();
  });

  it("says a failed Older under the rows it keeps", async () => {
    const user = userEvent.setup();
    serveTwoPages(() => apiError(500, "internal", "database is locked"));
    renderWithProviders(<ActivityHistory filter="all" layout="desktop" />);

    await user.click(await screen.findByRole("button", { name: "Older" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't load older entries: database is locked",
    );
    expect(await rowTexts()).toEqual([expect.stringContaining("Furiosa")]);
    expect(screen.getByRole("button", { name: "Older" })).toBeEnabled();
  });
});
