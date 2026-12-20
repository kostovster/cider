import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";

import { stubDesktop } from "@/test/music";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeSettingsMockup, settingsHandlers } from "@/test/settings";
import { SECTION_ANCHORS } from "@/routes/admin/settings/sections";
import { NetworkSecurity } from "@/routes/admin/settings/sections/NetworkSecurity";

function serveSection() {
  server.use(...settingsHandlers(makeSettingsMockup(new Date())));
}

describe("Network section", () => {
  it("renders each Network anchor as a named group holding its settings", async () => {
    stubDesktop();
    serveSection();

    renderWithProviders(<NetworkSecurity />);

    const groups = [
      ["local-network", "Local network"],
      ["diagnostics", "Advanced"],
    ] as const;
    expect(groups.map(([anchor]) => anchor)).toEqual(SECTION_ANCHORS.network);
    for (const [anchor, name] of groups) {
      expect(screen.getByRole("region", { name })).toHaveAttribute("id", anchor);
    }
    expect(screen.queryByRole("heading", { name: "Local network" })).toBeNull();

    const localNetwork = screen.getByRole("region", { name: "Local network" });
    expect(
      await within(localNetwork).findByRole("switch", { name: "Allow local-network addresses" }),
    ).toBeChecked();
    // R5-06 draws five: slskd as a source and as a download client, on the same local address.
    expect(
      await within(localNetwork).findByRole("region", { name: "Connections that use it 5" }),
    ).toBeInTheDocument();
  });

  it("shows the signing secret open under Advanced at the foot, read with the page", async () => {
    stubDesktop();
    serveSection();

    renderWithProviders(<NetworkSecurity />);

    const advanced = screen.getByRole("region", { name: "Advanced" });
    expect(within(advanced).queryByRole("button", { name: "Advanced" })).toBeNull();
    expect(await within(advanced).findByText("Loaded from disk")).toBeInTheDocument();
    expect(within(advanced).getByText("Signs API keys. Never shown.")).toBeInTheDocument();
  });

  it("keeps the page's text to its four lines around the switch and the list", async () => {
    stubDesktop();
    serveSection();

    renderWithProviders(<NetworkSecurity />);

    const localNetwork = screen.getByRole("region", { name: "Local network" });
    await within(localNetwork).findByRole("region", { name: "Connections that use it 5" });
    expect(
      within(localNetwork).getByText(
        "Lets your connections reach this machine and your home network.",
      ),
    ).toBeInTheDocument();
    expect(within(localNetwork).getByText("Turned off, these stop working.")).toBeInTheDocument();
    expect(
      within(localNetwork).getByText("Cloud-metadata addresses stay blocked either way."),
    ).toBeInTheDocument();
    expect(within(localNetwork).queryByText(/192\.168\.x\.x/)).toBeNull();
    expect(within(localNetwork).queryByText(/applies at once/)).toBeNull();
  });

  it("names the Local network group for screen readers only below lg too", async () => {
    serveSection();

    renderWithProviders(<NetworkSecurity />);

    expect(screen.getByRole("region", { name: "Local network" })).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: "Local network" })).toBeNull();
    expect(screen.getByRole("heading", { level: 2, name: "Advanced" })).toBeInTheDocument();
    expect(await screen.findByText("Loaded")).toBeInTheDocument();
    expect(screen.getByText("Signing secret")).toBeInTheDocument();
  });
});
