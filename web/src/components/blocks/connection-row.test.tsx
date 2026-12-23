import { useState, type ComponentProps } from "react";
import { describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Rss } from "lucide-react";

import { ConnectionRow } from "@/components/blocks/connection-row";
import { healthChip, sitOutChip } from "@/lib/status/connections";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";

const BENCHED = sitOutChip("timed_out");

type Props = ComponentProps<typeof ConnectionRow>;

function props(overrides: Partial<Props> = {}): Props {
  return {
    icon: Rss,
    name: "The Pirate Bay",
    chip: healthChip("healthy"),
    detail: "186 imported · about 24 s a search",
    onTest: vi.fn(),
    testPending: false,
    actions: [{ id: "delete", label: "Delete", destructive: true, onSelect: vi.fn() }],
    open: false,
    onEdit: vi.fn(),
    pane: <p>The fields</p>,
    ...overrides,
  };
}

function Toggling(overrides: Partial<Props>) {
  const [open, setOpen] = useState(false);
  return <ConnectionRow {...props(overrides)} open={open} onEdit={() => setOpen(!open)} />;
}

describe("ConnectionRow from lg", () => {
  it("draws the name, chip, reason and line, with Edit and a menu holding Test", async () => {
    stubDesktop();
    const user = userEvent.setup();
    const run = vi.fn();
    renderWithProviders(
      <ConnectionRow {...props({ onTest: run, reason: "connection refused" })} />,
    );

    expect(screen.getByText("connection refused")).toHaveClass("text-status-failed");
    expect(screen.queryByRole("button", { name: "Test The Pirate Bay" })).toBeNull();
    expect(screen.getByRole("button", { name: "Edit The Pirate Bay" })).toHaveAttribute(
      "data-variant",
      "outline",
    );
    await user.click(screen.getByRole("button", { name: "Actions for The Pirate Bay" }));
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Test", "Delete"]);
    await user.click(screen.getByRole("menuitem", { name: "Test" }));
    expect(run).toHaveBeenCalledOnce();
  });

  it("opens the pane under the row from Edit, which then reads Close", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderWithProviders(<Toggling />);

    expect(screen.queryByText("The fields")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Edit The Pirate Bay" }));

    expect(screen.getByText("The fields")).toBeInTheDocument();
    const close = screen.getByRole("button", { name: "Close The Pirate Bay" });
    expect(close).toHaveAttribute("aria-expanded", "true");
    await user.click(close);
    expect(screen.queryByText("The fields")).toBeNull();
  });

  it("leaves an open row Close alone, its fix and menu gone until the pane closes", async () => {
    stubDesktop();
    const user = userEvent.setup();
    renderWithProviders(<Toggling name="RuTracker" chip={BENCHED} fix="test-search" />);

    await user.click(screen.getByRole("button", { name: "Edit RuTracker" }));

    expect(screen.getByRole("button", { name: "Close RuTracker" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Test search RuTracker" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Actions for RuTracker" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Close RuTracker" }));
    expect(screen.getByRole("button", { name: "Test search RuTracker" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Actions for RuTracker" })).toBeInTheDocument();
  });

  it("gives a benched row the page's primary Test search, held while testing", () => {
    stubDesktop();
    renderWithProviders(
      <ConnectionRow
        {...props({ name: "RuTracker", chip: BENCHED, fix: "test-search", testPending: true })}
      />,
    );

    const test = screen.getByRole("button", { name: "Test search RuTracker" });
    expect(test).toHaveAttribute("data-variant", "default");
    expect(test).toBeDisabled();
    expect(test).toHaveTextContent("Testing…");
  });

  it("gives a row a probe can clear an outline Test beside Edit", () => {
    stubDesktop();
    renderWithProviders(
      <ConnectionRow
        {...props({ name: "Zamunda", chip: sitOutChip("auth_refused"), fix: "test" })}
      />,
    );

    expect(screen.getByRole("button", { name: "Test Zamunda" })).toHaveAttribute(
      "data-variant",
      "outline",
    );
    expect(screen.getByRole("button", { name: "Edit Zamunda" })).toBeInTheDocument();
  });
});

describe("ConnectionRow below lg", () => {
  it("opens the pane from the whole row, its chip leading the line", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Toggling phoneDetail="186 imported" />);

    const row = screen.getByRole("button", { name: /^The Pirate Bay/ });
    expect(row).toHaveTextContent("Healthy · 186 imported");
    expect(row).toHaveAttribute("aria-expanded", "false");
    await user.click(row);

    expect(screen.getByText("The fields")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Actions for The Pirate Bay" }));
    const items = await screen.findAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Delete"]);
  });

  it("gives a benched row a full-width Test search, its menu opening the pane", async () => {
    const user = userEvent.setup();
    renderWithProviders(<Toggling name="RuTracker" chip={BENCHED} fix="test-search" />);

    const test = screen.getByRole("button", { name: "Test search RuTracker" });
    expect(test).toHaveClass("w-full");
    expect(screen.getByText("Benched")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Actions for RuTracker" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));

    expect(screen.getByText("The fields")).toBeInTheDocument();
  });
});
