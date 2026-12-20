import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { CircleX } from "lucide-react";

import { HistoryFeed } from "@/components/blocks/history-feed";
import type { HistoryEntry } from "@/components/blocks/history-feed";
import { renderWithProviders } from "@/test/render";

const RELEASE = "Wildwood.2026.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX";

function entries(count: number): HistoryEntry[] {
  return Array.from({ length: count }, (_unused, index) => ({
    id: index,
    icon: CircleX,
    iconClassName: "text-status-failed",
    title: `Failed ${index}`,
    release: RELEASE,
    detail: "Stalled: no progress for 6 hours",
    at: new Date(2026, 10, 6 - index, 12).toISOString(),
  }));
}

describe("HistoryFeed", () => {
  it("says so when there is no history", () => {
    renderWithProviders(<HistoryFeed rows={[]} empty="Nothing has happened yet." />);
    expect(screen.getByText("Nothing has happened yet.")).toBeInTheDocument();
  });

  it("draws each event with its release in mono, its detail and its day", () => {
    renderWithProviders(<HistoryFeed rows={entries(1)} empty="" />);

    const row = screen.getByRole("listitem");
    expect(within(row).getByText("Failed 0")).toBeInTheDocument();
    expect(within(row).getByText(RELEASE)).toHaveClass("font-mono");
    expect(within(row).getByText("Stalled: no progress for 6 hours")).toBeInTheDocument();
    expect(within(row).getByText("6 Nov")).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("shows the newest four, then opens the earlier events in place", async () => {
    renderWithProviders(<HistoryFeed rows={entries(8)} empty="" />);

    expect(screen.getAllByRole("listitem")).toHaveLength(4);
    await userEvent.click(screen.getByRole("button", { name: "4 earlier events" }));

    expect(screen.getAllByRole("listitem")).toHaveLength(8);
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("shows as many as its host draws, then the earlier events", () => {
    renderWithProviders(<HistoryFeed rows={entries(79)} empty="" shown={3} />);

    expect(screen.getAllByRole("listitem")).toHaveLength(3);
    expect(screen.getByRole("button", { name: "76 earlier events" })).toBeInTheDocument();
  });
});
