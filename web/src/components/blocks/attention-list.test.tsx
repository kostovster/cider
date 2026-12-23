import { describe, expect, it } from "vitest";
import { render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router";

import type { AttentionItem } from "@/lib/attention";
import { factChip } from "@/lib/status/chip";
import { sitOutChip } from "@/lib/status/connections";
import { AttentionList } from "@/components/blocks/attention-list";

const SOURCE: AttentionItem = {
  kind: "source_sitting_out",
  key: "source_sitting_out:4",
  to: "/admin/settings/sources#indexers",
  title: "RuTracker",
  status: sitOutChip("auth_refused"),
  detail: "since 03:05",
  action: "Open",
  summary: "RuTracker login",
};

const REVIEW: AttentionItem = {
  kind: "review_pending",
  key: "review_pending",
  to: "/admin/library/review",
  title: "5 folders need a match",
  status: null,
  detail: "Mushroom Jazz and 4 more",
  action: "Review",
  summary: "5 folders",
};

const STUCK: AttentionItem = {
  kind: "grabs_stuck",
  key: "grabs_stuck",
  to: "/admin/downloads#downloading",
  title: "3 album grabs stuck",
  status: factChip("missing", "No progress in 3 days"),
  detail: "",
  action: "View",
  summary: "3 stuck grabs",
};

const SCAN: AttentionItem = {
  kind: "scan_waiting",
  key: "scan_waiting",
  to: "/admin/settings/plex#metadata",
  title: "Library scan is waiting for a TMDB API key",
  status: null,
  detail: "Music is scanning, 1,312 of 3,101 folders",
  action: "Add TMDB key",
  summary: "library scan",
  progress: 0.42,
};

function renderList(items: readonly AttentionItem[]) {
  render(
    <MemoryRouter>
      <AttentionList items={items} />
    </MemoryRouter>,
  );
  return within(screen.getByRole("list", { name: "Needs you" })).getAllByRole("listitem");
}

describe("AttentionList", () => {
  it("makes each row one link, in the order given, ending in its action word", () => {
    const rows = renderList([SOURCE, REVIEW, STUCK, SCAN]);
    const links = rows.map((row) => within(row).getByRole("link"));
    expect(links.map((link) => [link.textContent, link.getAttribute("href")])).toEqual([
      ["RuTrackerLogin refused · since 03:05Open", "/admin/settings/sources#indexers"],
      ["5 folders need a matchMushroom Jazz and 4 moreReview", "/admin/library/review"],
      ["3 album grabs stuckNo progress in 3 daysView", "/admin/downloads#downloading"],
      [
        "Library scan is waiting for a TMDB API keyMusic is scanning, 1,312 of 3,101 foldersAdd TMDB key",
        "/admin/settings/plex#metadata",
      ],
    ]);
  });

  it("draws Review as a link word, not a filled primary button", () => {
    const [review] = renderList([REVIEW]);
    const link = review && within(review).getByRole("link");
    expect(link?.className).not.toContain("bg-primary");
    expect(review && within(review).getByText("Review")).toHaveClass("text-link");
  });

  it("puts the status word in its tone and the scan's progress under its line", () => {
    const [source, scan] = renderList([SOURCE, SCAN]);
    expect(source && within(source).getByText("Login refused")).toHaveClass("text-status-failed");
    expect(scan && within(scan).getByRole("progressbar")).toHaveAttribute("aria-valuenow", "42");
  });
});
