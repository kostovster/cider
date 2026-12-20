import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import { ActivityHistory } from "@/components/blocks/activity-feed";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { apiError, makeActivityEntry } from "@/test/fixtures";

const NEWER = makeActivityEntry({ key: "2.1.2", title: "Furiosa" });
const OLDER = makeActivityEntry({ key: "1.1.1", title: "Dune" });

function serveTwoPages(older: () => Response) {
  const cursors: (string | null)[] = [];
  server.use(
    http.get("/api/activity", ({ request }) => {
      const cursor = new URL(request.url).searchParams.get("cursor");
      cursors.push(cursor);
      return cursor === null ? HttpResponse.json({ items: [NEWER], nextCursor: "2.1.2" }) : older();
    }),
  );
  return cursors;
}

function rowTitles(): string[] {
  return within(screen.getByRole("list", { name: "History" }))
    .getAllByRole("listitem")
    .map((row) => row.textContent ?? "");
}

describe("ActivityHistory", () => {
  it("appends the older page under the first when Older is pressed", async () => {
    const user = userEvent.setup();
    const cursors = serveTwoPages(() => HttpResponse.json({ items: [OLDER], nextCursor: null }));
    renderWithProviders(<ActivityHistory filter="all" layout="desktop" />);

    await user.click(await screen.findByRole("button", { name: "Older" }));

    expect(await screen.findByRole("link", { name: "Dune" })).toBeInTheDocument();
    expect(rowTitles()).toEqual([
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
    expect(rowTitles()).toEqual([expect.stringContaining("Furiosa")]);
    expect(screen.getByRole("button", { name: "Older" })).toBeEnabled();
  });
});
