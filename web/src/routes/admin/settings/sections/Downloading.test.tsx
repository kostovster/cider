import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";

import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { makeSettingsMockup, settingsHandlers } from "@/test/settings";
import { SECTION_ANCHORS } from "@/routes/admin/settings/sections";
import { Downloading } from "@/routes/admin/settings/sections/Downloading";

describe("Downloading section", () => {
  it("draws R5-03: the clients, After download and the blocklist sentence, each at its anchor", async () => {
    stubDesktop();
    server.use(...settingsHandlers(makeSettingsMockup(new Date())));

    renderWithProviders(<Downloading />);

    const groups = [
      ["download-clients", /^Download clients/],
      ["after-download", /^After download$/],
      ["blocklist-summary", /^Blocklist$/],
    ] as const;
    expect(groups.map(([anchor]) => anchor)).toEqual(SECTION_ANCHORS.downloading);
    for (const [anchor, name] of groups) {
      expect(screen.getByRole("region", { name })).toHaveAttribute("id", anchor);
    }

    const clients = screen.getByRole("region", { name: /^Download clients/ });
    expect(await within(clients).findByText("qBittorrent")).toBeInTheDocument();
    const after = screen.getByRole("region", { name: "After download" });
    expect(
      await within(after).findByText("14 movies and episodes and 212 albums are done already"),
    ).toBeInTheDocument();
    expect(within(clients).getByText("Where cider sends what it grabs.")).toBeInTheDocument();
    expect(within(after).queryByRole("switch", { name: /imported/i })).not.toBeInTheDocument();
    const blocklist = screen.getByRole("region", { name: "Blocklist" });
    expect(await within(blocklist).findByText("193 blocked releases")).toBeInTheDocument();
  });
});
