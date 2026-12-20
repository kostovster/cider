import { afterEach, describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { AppearanceCard } from "@/components/blocks/appearance-card";
import { useUiStore } from "@/store";
import { stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";

afterEach(() => {
  useUiStore.getState().setTheme("system");
});

describe("AppearanceCard", () => {
  it("shows the stored theme as selected", () => {
    useUiStore.getState().setTheme("dark");
    renderWithProviders(<AppearanceCard />);

    const group = screen.getByRole("radiogroup", { name: "Theme" });
    expect(within(group).getByRole("radio", { name: "Dark" })).toHaveAttribute(
      "aria-checked",
      "true",
    );
    expect(within(group).getByRole("radio", { name: "System" })).toHaveAttribute(
      "aria-checked",
      "false",
    );
  });

  it("applies and remembers a theme for this browser", async () => {
    const user = userEvent.setup();
    renderWithProviders(<AppearanceCard />);

    await user.click(screen.getByRole("radio", { name: "Light" }));

    expect(useUiStore.getState().theme).toBe("light");
    expect(screen.getByRole("radio", { name: "Light" })).toHaveAttribute("aria-checked", "true");
    expect(localStorage.getItem("cider.theme")).toBe("light");
  });

  it("is a Theme row from lg", () => {
    stubDesktop();
    renderWithProviders(<AppearanceCard />);

    expect(screen.getByText("Theme")).toBeVisible();
    expect(screen.getByRole("radiogroup", { name: "Theme" })).toHaveClass("inline-flex");
  });

  it("is the bar alone below lg, its three options sharing the row", () => {
    renderWithProviders(<AppearanceCard />);

    expect(screen.queryByText("Theme")).not.toBeInTheDocument();
    expect(screen.getByRole("radiogroup", { name: "Theme" })).toHaveClass("flex", "w-full");
    for (const radio of screen.getAllByRole("radio")) {
      expect(radio).toHaveClass("flex-1", "h-11");
    }
  });
});
