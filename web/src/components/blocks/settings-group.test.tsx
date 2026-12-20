import { describe, expect, it } from "vitest";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link } from "react-router";

import { SettingsGroup } from "@/components/blocks/settings-group";
import { Card, CardHeader, CardTitle } from "@/components/ui/card";
import { useAnchorHighlight } from "@/hooks/useAnchorHighlight";
import { renderWithProviders } from "@/test/render";

function DiagnosticsPage() {
  useAnchorHighlight();
  return (
    <>
      <Link to="#diagnostics">Jump to diagnostics</Link>
      <SettingsGroup anchor="diagnostics" title="Diagnostics" advanced>
        <p>Probe details</p>
      </SettingsGroup>
    </>
  );
}

describe("SettingsGroup", () => {
  it("renders an anchored region labelled by its title, with description, status and actions", () => {
    renderWithProviders(
      <SettingsGroup
        anchor="indexers"
        title="Indexers"
        description="Trackers cider searches for releases."
        status={<span>2 healthy</span>}
        actions={<button type="button">Add indexer</button>}
      >
        <p>Indexer rows</p>
      </SettingsGroup>,
    );

    const region = screen.getByRole("region", { name: "Indexers" });
    expect(region).toHaveAttribute("id", "indexers");
    expect(region).toHaveAttribute("tabindex", "-1");
    expect(screen.getByRole("heading", { name: "Indexers" })).toBeInTheDocument();
    expect(screen.getByText("Trackers cider searches for releases.")).toBeInTheDocument();
    expect(screen.getByText("2 healthy")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add indexer" })).toBeInTheDocument();
    expect(screen.getByText("Indexer rows")).toBeInTheDocument();
  });

  it("names a group around a self-titled card by its label, without adding a heading", () => {
    renderWithProviders(
      <SettingsGroup anchor="metadata" label="Metadata">
        <Card>
          <CardHeader>
            <CardTitle>Metadata</CardTitle>
          </CardHeader>
        </Card>
      </SettingsGroup>,
    );

    expect(screen.getByRole("region", { name: "Metadata" })).toHaveAttribute("id", "metadata");
    expect(screen.queryByRole("heading")).not.toBeInTheDocument();
  });

  it("keeps the anchor mounted while an advanced body is collapsed, and expands on demand", async () => {
    const user = userEvent.setup();
    renderWithProviders(
      <SettingsGroup anchor="diagnostics" title="Diagnostics" advanced>
        <p>Probe details</p>
      </SettingsGroup>,
    );

    expect(screen.getByRole("region", { name: "Diagnostics" })).toHaveAttribute(
      "id",
      "diagnostics",
    );
    const toggle = screen.getByRole("button", { name: "Advanced" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Probe details")).not.toBeInTheDocument();

    await user.click(toggle);

    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("Probe details")).toBeInTheDocument();
  });

  it("opens an advanced body when the page loads on its anchor", () => {
    renderWithProviders(<DiagnosticsPage />, ["/settings#diagnostics"]);

    expect(screen.getByRole("button", { name: "Advanced" })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    expect(screen.getByText("Probe details")).toBeInTheDocument();
  });

  it("opens an advanced body when navigation lands on its anchor, including a repeat visit", async () => {
    const user = userEvent.setup();
    renderWithProviders(<DiagnosticsPage />, ["/settings"]);
    const toggle = screen.getByRole("button", { name: "Advanced" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");

    await user.click(screen.getByRole("link", { name: "Jump to diagnostics" }));
    expect(await screen.findByText("Probe details")).toBeInTheDocument();

    await user.click(toggle);
    expect(screen.queryByText("Probe details")).not.toBeInTheDocument();

    await user.click(screen.getByRole("link", { name: "Jump to diagnostics" }));
    expect(await screen.findByText("Probe details")).toBeInTheDocument();
  });

  it("takes focus and the highlight attribute when the anchor is targeted", async () => {
    renderWithProviders(<DiagnosticsPage />, ["/settings#diagnostics"]);

    const region = screen.getByRole("region", { name: "Diagnostics" });
    await waitFor(() => expect(region).toHaveFocus());
    expect(region).toHaveAttribute("data-highlighted");
  });
});
