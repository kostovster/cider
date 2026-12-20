import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { stubDesktop } from "@/test/music";
import { qualityHandlers } from "@/test/quality-servers";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { Quality, QualityPhoneAdd } from "@/routes/admin/settings/sections/Quality";

describe("Quality section", () => {
  it("renders the profiles and the album types as named groups holding their rows", async () => {
    stubDesktop();
    server.use(...qualityHandlers());

    renderWithProviders(<Quality />);

    const profiles = await screen.findByRole("region", { name: "Profiles 3" });
    expect(profiles).toHaveAttribute("id", "quality-profiles");
    expect(await within(profiles).findAllByRole("button", { name: /^Edit / })).toHaveLength(3);

    const albumTypes = screen.getByRole("region", { name: /^Album types/ });
    expect(albumTypes).toHaveAttribute("id", "metadata-profiles");
    expect(
      await within(albumTypes).findByText("Albums, EPs, Live, Soundtrack"),
    ).toBeInTheDocument();
  });

  it("draws both Add buttons outline from lg, so no filled primary is on the page", async () => {
    stubDesktop();
    server.use(...qualityHandlers());

    renderWithProviders(<Quality />);

    const adds = [
      await screen.findByRole("button", { name: "Add profile" }),
      await screen.findByRole("button", { name: "Add album type" }),
    ];
    expect(adds.map((add) => add.getAttribute("data-variant"))).toEqual(["outline", "outline"]);
  });

  it("on the phone, opens each profile's and album type's editor from its row and has no Add button", async () => {
    const user = userEvent.setup();
    server.use(...qualityHandlers());

    renderWithProviders(<Quality />);

    await user.click(await screen.findByRole("button", { name: /^Standard/ }));
    expect(await screen.findByRole("dialog", { name: "Edit Standard" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.click(await screen.findByRole("button", { name: /^High Quality/ }));
    expect(await screen.findByRole("dialog", { name: "Edit High Quality" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Add profile" })).toBeNull();
  });

  it("the phone's + adds a quality profile or an album type", async () => {
    const user = userEvent.setup();
    server.use(...qualityHandlers());

    renderWithProviders(<QualityPhoneAdd />);

    await user.click(screen.getByRole("button", { name: "Add profile" }));
    await user.click(await screen.findByRole("menuitem", { name: "Album type" }));
    expect(await screen.findByRole("dialog", { name: "Add metadata profile" })).toBeInTheDocument();
    await user.keyboard("{Escape}");

    await user.click(screen.getByRole("button", { name: "Add profile" }));
    await user.click(await screen.findByRole("menuitem", { name: "Quality profile" }));
    expect(await screen.findByRole("dialog", { name: "Add quality profile" })).toBeInTheDocument();
  });
});
