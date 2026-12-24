import { describe, expect, it, vi } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { QueryClient } from "@tanstack/react-query";
import { http, HttpResponse } from "msw";

import type { ReviewItemView, ReviewPage } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { server } from "@/test/server";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { apiError, makeReviewCandidate } from "@/test/fixtures";
import { makeScanReviewMockup } from "@/test/mockups/scan-review";
import { SearchAnotherTitle } from "@/routes/admin/library/review-search";

const MOCKUP = makeScanReviewMockup(Date.now());
const [MUSHROOM_JAZZ] = MOCKUP.page.items;

function row(): ReviewItemView {
  if (!MUSHROOM_JAZZ) throw new Error("no mockup row");
  return MUSHROOM_JAZZ;
}

function cachedPage(): QueryClient {
  const queryClient = testQueryClient();
  queryClient.setQueryData<ReviewPage>(queryKeys.scanReview(), MOCKUP.page);
  return queryClient;
}

describe("SearchAnotherTitle", () => {
  it("opens from its row", async () => {
    const onOpenChange = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(
      <SearchAnotherTitle item={row()} layout="desktop" open={false} onOpenChange={onOpenChange} />,
    );

    await user.click(screen.getByRole("button", { name: "Search another title" }));
    expect(onOpenChange).toHaveBeenCalledWith(true);
  });

  it("searches the trimmed title and puts the row's new candidates in the queue", async () => {
    const searched = makeReviewCandidate({
      id: "mbid:farina:mj-ltd",
      title: "Mushroom Jazz (limited edition)",
      artist: "Mark Farina",
    });
    const bodies: unknown[] = [];
    server.use(
      http.post("/api/library/scan/review/101/search", async ({ request }) => {
        bodies.push(await request.json());
        return HttpResponse.json({ ...row(), candidates: [searched] });
      }),
    );
    const queryClient = cachedPage();
    const onOpenChange = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(
      <SearchAnotherTitle item={row()} layout="desktop" open onOpenChange={onOpenChange} />,
      ["/"],
      { queryClient },
    );

    const field = screen.getByRole("textbox", { name: "Search another title" });
    expect(field).toHaveValue("Mushroom Jazz");
    expect(field).toHaveFocus();
    await user.clear(field);
    await user.type(field, "  Mushroom Jazz limited  ");
    await user.click(screen.getByRole("button", { name: "Search" }));

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(bodies).toEqual([{ query: "Mushroom Jazz limited" }]);
    const page = queryClient.getQueryData<ReviewPage>(queryKeys.scanReview());
    expect(page?.items.find((item) => item.id === 101)?.candidates).toEqual([searched]);
  });

  it("keeps Search off for an empty title", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <SearchAnotherTitle item={row()} layout="phone" open onOpenChange={() => undefined} />,
    );

    await user.clear(screen.getByRole("textbox", { name: "Search another title" }));
    expect(screen.getByRole("button", { name: "Search" })).toBeDisabled();
  });

  it("shows a failed search under the field and stays open", async () => {
    server.use(
      http.post("/api/library/scan/review/101/search", () =>
        apiError(502, "provider", "MusicBrainz did not answer."),
      ),
    );
    const onOpenChange = vi.fn();
    const user = userEvent.setup();
    renderWithProviders(
      <SearchAnotherTitle item={row()} layout="desktop" open onOpenChange={onOpenChange} />,
    );

    await user.click(screen.getByRole("button", { name: "Search" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("MusicBrainz did not answer.");
    expect(onOpenChange).not.toHaveBeenCalled();
  });
});
