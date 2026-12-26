import { afterEach, describe, expect, it, vi } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { CalendarTokenView, CreatedCalendarToken } from "@/lib/api";
import { CalendarFeedButton, CalendarFeedRow } from "@/components/blocks/calendar-feed-dialog";
import { holdClosing } from "@/test/closing";
import { renderedEdgeStripes } from "@/test/edge-stripes";
import { apiError, makeCalendarTokenView, makeCreatedCalendarToken } from "@/test/fixtures";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";

// 5 Jul 2026, 09:00 UTC.
const FIFTH_OF_JULY = 1_783_242_000;

const FAMILY = makeCalendarTokenView({
  id: 1,
  name: "Family calendar",
  created_at: FIFTH_OF_JULY,
  last_used_at: FIFTH_OF_JULY,
});
const REVOKED = makeCalendarTokenView({ id: 2, name: "Old laptop", revoked: true });
const MADE = makeCreatedCalendarToken({ id: 3, name: null, token: "ct_made_up_made_up_made_up" });
const FIRST = makeCreatedCalendarToken({ id: 3, name: null, token: "ct_first_token_aaaaaaaaaaaa" });
const SECOND = makeCreatedCalendarToken({
  id: 4,
  name: null,
  token: "ct_second_token_bbbbbbbbbbb",
});

function serveLinks(initial: CalendarTokenView[]) {
  let links = initial;
  const calls = { made: 0, revoked: [] as number[] };
  server.use(
    http.get("/api/calendar/tokens", () => HttpResponse.json(links)),
    http.post("/api/calendar/tokens", () => {
      calls.made += 1;
      links = [
        makeCalendarTokenView({
          id: MADE.id,
          name: null,
          created_at: Math.floor(Date.now() / 1000),
        }),
        ...links,
      ];
      return HttpResponse.json(MADE, { status: 201 });
    }),
    http.delete("/api/calendar/tokens/:id", ({ params }) => {
      calls.revoked.push(Number(params.id));
      links = links.map((link) =>
        link.id === Number(params.id) ? { ...link, revoked: true } : link,
      );
      return new HttpResponse(null, { status: 204 });
    }),
  );
  return calls;
}

async function openFeed(user: ReturnType<typeof userEvent.setup>): Promise<HTMLElement> {
  renderWithProviders(
    <>
      <CalendarFeedButton />
      <Toaster />
    </>,
  );
  await user.click(screen.getByRole("button", { name: "Calendar feed" }));
  return screen.findByRole("dialog", { name: "Calendar feed" });
}

function serveMadeInTurn(made: readonly CreatedCalendarToken[]) {
  let calls = 0;
  server.use(
    http.get("/api/calendar/tokens", () => HttpResponse.json([])),
    http.post("/api/calendar/tokens", () => {
      const next = made[Math.min(calls, made.length - 1)];
      calls += 1;
      return HttpResponse.json(next, { status: 201 });
    }),
  );
}

function stubClipboard() {
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  return writeText;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("a calendar feed that closes on a new link", () => {
  it.each([
    ["dialog", CalendarFeedButton],
    ["sheet", CalendarFeedRow],
  ])("keeps the link in the %s until it is gone", async (_shape, Feed) => {
    holdClosing();
    const user = userEvent.setup();
    serveLinks([FAMILY]);
    renderWithProviders(<Feed />);
    await user.click(await screen.findByRole("button", { name: "Calendar feed" }));
    const feed = await screen.findByRole("dialog", { name: "Calendar feed" });
    await user.click(within(feed).getByRole("button", { name: "New feed link" }));
    await within(feed).findByText("Feed link made");

    await user.click(within(feed).getByRole("button", { name: "Done" }));

    expect(feed).toHaveAttribute("data-state", "closed");
    expect(within(feed).getByText("Feed link made")).toBeInTheDocument();
    expect(within(feed).getByRole("button", { name: "Another link" })).toBeInTheDocument();
  });
});

describe("CalendarFeedButton", () => {
  it("opens the dialog on every link not revoked, with when it was made and last read", async () => {
    const user = userEvent.setup();
    serveLinks([FAMILY, REVOKED]);
    const card = await openFeed(user);
    expect(await within(card).findByText("Family calendar")).toBeInTheDocument();
    expect(within(card).getByText("Made 5 Jul · last read 5 Jul · never expires")).toBeVisible();
    expect(within(card).queryByText("Old laptop")).not.toBeInTheDocument();
    expect(within(card).getAllByRole("button", { name: "Revoke" })).toHaveLength(1);
  });

  it("shows a new link once, with Copy, beside every link with Revoke", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    const calls = serveLinks([FAMILY]);
    const dialog = await openFeed(user);
    await user.click(within(dialog).getByRole("button", { name: "New feed link" }));

    expect(calls.made).toBe(1);
    expect(within(dialog).getByText("Feed link made")).toBeInTheDocument();
    const url = `${window.location.origin}/api/calendar.ics?token=${MADE.token}`;
    expect(within(dialog).getByRole("status", { name: "Feed link" })).toHaveTextContent(url);
    await user.click(within(dialog).getByRole("button", { name: "Copy" }));
    expect(writeText).toHaveBeenCalledWith(url);
    expect(within(dialog).getByRole("button", { name: "Copied" })).toBeInTheDocument();
    await waitFor(() =>
      expect(within(dialog).getAllByRole("button", { name: "Revoke" })).toHaveLength(2),
    );

    await user.click(within(dialog).getByRole("button", { name: "Done" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(screen.queryByText(MADE.token, { exact: false })).not.toBeInTheDocument();
  });

  it("marks the new link's notice by its icon and words, with no stripe at its edge", async () => {
    const user = userEvent.setup();
    serveLinks([FAMILY]);
    const dialog = await openFeed(user);
    await user.click(within(dialog).getByRole("button", { name: "New feed link" }));

    const notice = within(dialog).getByText("Feed link made").closest(".rounded-lg");
    expect(notice).not.toBeNull();
    expect(notice && renderedEdgeStripes(notice)).toEqual([]);
  });

  it("offers a manual copy when the clipboard refuses", async () => {
    const user = userEvent.setup();
    vi.stubGlobal("navigator", { ...navigator, clipboard: undefined });
    serveLinks([]);
    const dialog = await openFeed(user);
    await user.click(within(dialog).getByRole("button", { name: "New feed link" }));
    await user.click(within(dialog).getByRole("button", { name: "Copy" }));

    expect(within(dialog).getByRole("alert")).toHaveTextContent(
      "The link could not be copied: select it and copy it.",
    );
  });

  it("shows Copy, not Copied, for a new link that has not been copied", async () => {
    const user = userEvent.setup();
    const writeText = stubClipboard();
    serveMadeInTurn([FIRST, SECOND]);
    const dialog = await openFeed(user);
    await user.click(within(dialog).getByRole("button", { name: "New feed link" }));
    await user.click(within(dialog).getByRole("button", { name: "Copy" }));
    expect(within(dialog).getByRole("button", { name: "Copied" })).toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "Another link" }));
    await waitFor(() =>
      expect(within(dialog).getByRole("status", { name: "Feed link" })).toHaveTextContent(
        SECOND.token,
      ),
    );
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(within(dialog).queryByRole("button", { name: "Copied" })).not.toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: "Copy" })).toBeInTheDocument();
  });

  it("drops the manual-copy line once another link shows", async () => {
    const user = userEvent.setup();
    vi.stubGlobal("navigator", { ...navigator, clipboard: undefined });
    serveMadeInTurn([FIRST, SECOND]);
    const dialog = await openFeed(user);
    await user.click(within(dialog).getByRole("button", { name: "New feed link" }));
    await user.click(within(dialog).getByRole("button", { name: "Copy" }));
    expect(within(dialog).getByRole("alert")).toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "Another link" }));
    await waitFor(() =>
      expect(within(dialog).getByRole("status", { name: "Feed link" })).toHaveTextContent(
        SECOND.token,
      ),
    );
    expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument();
  });

  it("revokes a link and confirms it", async () => {
    const user = userEvent.setup();
    const calls = serveLinks([FAMILY]);
    const dialog = await openFeed(user);

    await user.click(await within(dialog).findByRole("button", { name: "Revoke" }));

    expect(await screen.findByText("Feed link revoked")).toBeInTheDocument();
    expect(calls.revoked).toEqual([1]);
    await waitFor(() => expect(screen.queryByText("Family calendar")).not.toBeInTheDocument());
  });

  it("says on the link's row when a revoke fails, with no toast", async () => {
    const user = userEvent.setup();
    serveLinks([FAMILY]);
    server.use(
      http.delete("/api/calendar/tokens/:id", () =>
        apiError(500, "internal", "The link could not be revoked."),
      ),
    );
    const dialog = await openFeed(user);

    await user.click(await within(dialog).findByRole("button", { name: "Revoke" }));

    const row = (await screen.findByText("Family calendar")).closest("li");
    expect(row && (await within(row).findByRole("alert"))).toHaveTextContent(
      "The link could not be revoked.",
    );
    expect(screen.queryByText("Feed link revoked")).not.toBeInTheDocument();
  });

  it("says under New feed link when a link cannot be made", async () => {
    const user = userEvent.setup();
    serveLinks([]);
    server.use(
      http.post("/api/calendar/tokens", () => apiError(500, "internal", "No link was made.")),
    );
    const dialog = await openFeed(user);

    await user.click(within(dialog).getByRole("button", { name: "New feed link" }));

    expect(await within(dialog).findByRole("alert")).toHaveTextContent("No link was made.");
    expect(within(dialog).queryByText("Feed link made")).not.toBeInTheDocument();
  });

  it("opens the feed dialog on every link not revoked, with Revoke", async () => {
    const user = userEvent.setup();
    serveLinks([FAMILY, REVOKED]);
    const dialog = await openFeed(user);
    expect(await within(dialog).findByText("Family calendar")).toBeInTheDocument();
    expect(within(dialog).queryByText("Old laptop")).not.toBeInTheDocument();
    expect(within(dialog).getAllByRole("button", { name: "Revoke" })).toHaveLength(1);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("shows a new link once inside the dialog, which only Done closes", async () => {
    const user = userEvent.setup();
    const calls = serveLinks([FAMILY]);
    const dialog = await openFeed(user);
    await user.click(within(dialog).getByRole("button", { name: "New feed link" }));

    expect(await within(dialog).findByText("Feed link made")).toBeInTheDocument();
    expect(calls.made).toBe(1);
    await user.keyboard("{Escape}");
    expect(screen.getByRole("dialog", { name: "Calendar feed" })).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Done" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: "Calendar feed" }));
    expect(await screen.findByRole("button", { name: "New feed link" })).toBeInTheDocument();
    expect(screen.queryByText("Feed link made")).not.toBeInTheDocument();
  });
});

describe("CalendarFeedRow", () => {
  it("counts the links and opens the feed sheet, where a new link shows once", async () => {
    const user = userEvent.setup();
    serveLinks([FAMILY, REVOKED]);
    renderWithProviders(<CalendarFeedRow />);

    const row = await screen.findByRole("button", { name: "Calendar feed" });
    await waitFor(() => expect(row).toHaveAccessibleDescription("1 link · last read 5 Jul"));
    await user.click(row);

    const sheet = await screen.findByRole("dialog", { name: "Calendar feed" });
    expect(within(sheet).getByText("Family calendar")).toBeInTheDocument();
    await user.click(within(sheet).getByRole("button", { name: "New feed link" }));
    expect(await within(sheet).findByText("Feed link made")).toBeInTheDocument();
    expect(within(sheet).getByRole("button", { name: "Copy link" })).toBeInTheDocument();
    expect(within(sheet).getByRole("button", { name: "Another link" })).toBeInTheDocument();

    await user.click(within(sheet).getByRole("button", { name: "Done" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("brings each new link's notice into view in the sheet", async () => {
    const user = userEvent.setup();
    const scrolled = vi.spyOn(Element.prototype, "scrollIntoView");
    serveMadeInTurn([FIRST, SECOND]);
    renderWithProviders(<CalendarFeedRow />);

    await user.click(await screen.findByRole("button", { name: "Calendar feed" }));
    const sheet = await screen.findByRole("dialog", { name: "Calendar feed" });
    await user.click(within(sheet).getByRole("button", { name: "New feed link" }));
    const notice = await within(sheet).findByText("Feed link made");
    expect(scrolled.mock.contexts.at(-1)).toContainElement(notice);

    await user.click(within(sheet).getByRole("button", { name: "Another link" }));
    await waitFor(() => expect(scrolled.mock.contexts.at(-1)).toHaveTextContent(SECOND.token));
    expect(scrolled.mock.contexts.at(-1)).toHaveTextContent("Feed link made");
    scrolled.mockRestore();
  });

  it("shows Copy link, not Copied, for another link in the sheet", async () => {
    const user = userEvent.setup();
    const writeText = stubClipboard();
    serveMadeInTurn([FIRST, SECOND]);
    renderWithProviders(<CalendarFeedRow />);

    await user.click(await screen.findByRole("button", { name: "Calendar feed" }));
    const sheet = await screen.findByRole("dialog", { name: "Calendar feed" });
    await user.click(within(sheet).getByRole("button", { name: "New feed link" }));
    await user.click(await within(sheet).findByRole("button", { name: "Copy link" }));
    expect(within(sheet).getByRole("button", { name: "Copied" })).toBeInTheDocument();

    await user.click(within(sheet).getByRole("button", { name: "Another link" }));
    await waitFor(() =>
      expect(within(sheet).getByRole("status", { name: "Feed link" })).toHaveTextContent(
        SECOND.token,
      ),
    );
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(within(sheet).queryByRole("button", { name: "Copied" })).not.toBeInTheDocument();
    expect(within(sheet).getByRole("button", { name: "Copy link" })).toBeInTheDocument();
  });
});
