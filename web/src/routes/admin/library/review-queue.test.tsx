import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";

import { renderWithProviders } from "@/test/render";
import { makeReviewItem } from "@/test/fixtures";
import { makeScanReviewMockup } from "@/test/mockups/scan-review";
import { ReviewQueue } from "@/routes/admin/library/review-queue";
import { SCAN_REVIEW_PATH } from "@/lib/pages";

const MOCKUP = makeScanReviewMockup(Date.now());

describe("ReviewQueue", () => {
  it("lists each folder with its artist, file count and top score, a refused one by its chip", () => {
    renderWithProviders(<ReviewQueue items={MOCKUP.page.items} total={5} selectedId={214} />, [
      SCAN_REVIEW_PATH,
    ]);

    const queue = screen.getByRole("navigation", { name: "Review queue" });
    expect(queue).toHaveTextContent("5 to review");
    expect(queue).toHaveTextContent("Oldest first");
    const rows = within(queue).getAllByRole("link");
    expect(rows.map((row) => row.textContent)).toEqual([
      "Mushroom Jazz (1996)Mark Farina · 12 filesRefused",
      "HomeElectro Deluxe · 1 file94%",
      "Liquid SpiritGregory Porter · 1 file96%",
      "Crème 2 la crème (Summertape)Grödash · 1 file88%",
      "OlderYael Naïm · 1 file95%",
    ]);
  });

  it("marks the selected folder and links each to its own selection", () => {
    renderWithProviders(<ReviewQueue items={MOCKUP.page.items} total={5} selectedId={214} />, [
      SCAN_REVIEW_PATH,
    ]);

    const selected = screen.getByRole("link", { current: true });
    expect(selected).toHaveTextContent("Liquid Spirit");
    expect(screen.getByRole("link", { name: /Older/ })).toHaveAttribute(
      "href",
      `${SCAN_REVIEW_PATH}?item=221`,
    );
  });

  it("says a folder with no candidate has no match, and that more folders wait", () => {
    renderWithProviders(
      <ReviewQueue items={[makeReviewItem({ candidates: [] })]} total={240} selectedId={1} />,
      [SCAN_REVIEW_PATH],
    );

    expect(screen.getByRole("link")).toHaveTextContent("No match");
    expect(screen.getByText(/^The oldest 1 are listed/)).toBeInTheDocument();
    expect(screen.getByText("240 to review")).toBeInTheDocument();
  });
});
