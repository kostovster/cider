import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";

import { SettingsNav } from "@/components/blocks/settings-nav";
import { renderWithProviders } from "@/test/render";

function links() {
  return within(screen.getByRole("navigation", { name: "Settings sections" })).getAllByRole("link");
}

describe("SettingsNav", () => {
  it("lists Account set apart above the seven sections", () => {
    renderWithProviders(<SettingsNav current={null} health={{}} isDirty={() => false} />);

    expect(links().map((link) => link.textContent)).toEqual([
      "Account",
      "Sources",
      "Downloading",
      "Library",
      "Media servers",
      "Quality",
      "Access",
      "Network",
    ]);
    expect(links()[0]?.parentElement).toHaveClass("mb-3.5");
  });

  it("marks the current section's own page as the page, and a page below it as the section", () => {
    const { unmount } = renderWithProviders(
      <SettingsNav current={{ id: "quality", ownPage: true }} health={{}} isDirty={() => false} />,
    );
    expect(screen.getByRole("link", { name: "Quality" })).toHaveAttribute("aria-current", "page");
    unmount();

    renderWithProviders(
      <SettingsNav
        current={{ id: "downloading", ownPage: false }}
        health={{}}
        isDirty={() => false}
      />,
    );
    expect(screen.getByRole("link", { name: "Downloading" })).toHaveAttribute(
      "aria-current",
      "true",
    );
  });

  it("dots a failing section red and one to look at in the missing tone, each with words", () => {
    renderWithProviders(
      <SettingsNav
        current={null}
        health={{ sources: "failed", library: "missing" }}
        isDirty={() => false}
      />,
    );

    const sources = screen.getByRole("link", { name: "Sources (failing)" });
    expect(sources.querySelector(".bg-status-failed-dot")).not.toBeNull();
    const library = screen.getByRole("link", { name: "Library (needs attention)" });
    expect(library.querySelector(".bg-status-missing-dot")).not.toBeNull();
    expect(screen.getByRole("link", { name: "Downloading" })).toBeInTheDocument();
  });

  it("dots a section holding unsaved changes", () => {
    renderWithProviders(<SettingsNav current={null} health={{}} isDirty={(id) => id === "plex"} />);

    expect(
      screen.getByRole("link", { name: "Media servers (unsaved changes)" }),
    ).toBeInTheDocument();
  });
});
