import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Switch } from "./switch";

describe("Switch DS form-controls fidelity", () => {
  it("sizes the default track as the settings .switch: 52x32 below lg, 44x24 from lg", () => {
    render(<Switch aria-label="RSS sync" />);
    const root = screen.getByRole("switch");
    expect(root).toHaveClass(
      "data-[size=default]:w-13",
      "data-[size=default]:h-8",
      "lg:data-[size=default]:w-11",
      "lg:data-[size=default]:h-6",
    );
  });

  it("draws no shadow at any size", () => {
    for (const size of ["default", "drawn", "sm"] as const) {
      const { unmount } = render(<Switch aria-label="RSS sync" size={size} />);
      expect(screen.getByRole("switch").className).not.toContain("shadow");
      unmount();
    }
  });

  it("draws an off state with the switch track and a visible switch border", () => {
    render(<Switch aria-label="RSS sync" />);
    const root = screen.getByRole("switch");
    expect(root).toHaveClass(
      "data-[state=unchecked]:bg-switch-track",
      "data-[state=unchecked]:border-switch-border",
    );
    expect(root.className).not.toContain("border-transparent data-[state=unchecked]");
  });

  it("keeps the on state as a link track with no ring", () => {
    render(<Switch aria-label="RSS sync" />);
    const root = screen.getByRole("switch");
    expect(root).toHaveClass(
      "data-[state=checked]:bg-link",
      "data-[state=checked]:border-transparent",
    );
  });

  it("uses one thumb size on or off, 26px below lg and 18px from lg, in the switch thumb colours", () => {
    render(<Switch aria-label="RSS sync" />);
    const thumb = screen.getByRole("switch").querySelector('[data-slot="switch-thumb"]');
    if (!(thumb instanceof HTMLElement)) {
      throw new Error("switch thumb not rendered");
    }
    expect(thumb).toHaveClass(
      "group-data-[size=default]/switch:size-6.5",
      "lg:group-data-[size=default]/switch:size-4.5",
      "group-data-[size=default]/switch:data-[state=unchecked]:translate-x-[2px]",
      "group-data-[size=default]/switch:data-[state=checked]:translate-x-5.5",
    );
    expect(thumb.className).not.toMatch(/size=default\]\/switch:data-\[state=\w+\]:size-/);
    expect(thumb.className).toContain("data-[state=checked]:bg-switch-thumb-checked");
    expect(thumb.className).toContain("data-[state=unchecked]:bg-switch-thumb");
  });

  it("draws the mockups' 36x20 switch, on in --primary, at the drawn size", () => {
    render(<Switch aria-label="Search for missing on save" size="drawn" defaultChecked />);
    const root = screen.getByRole("switch");
    expect(root).toHaveAttribute("data-size", "drawn");
    expect(root).toHaveClass(
      "data-[size=drawn]:h-5",
      "data-[size=drawn]:w-9",
      "data-[size=drawn]:data-[state=checked]:bg-primary",
    );
  });

  it("centres the drawn track in a 44x44 control at the target size", () => {
    render(<Switch aria-label="Monitor season 2" size="target" defaultChecked />);
    const root = screen.getByRole("switch");
    expect(root).toHaveAttribute("data-size", "target");
    expect(root).toHaveClass(
      "data-[size=target]:size-[44px]",
      "data-[size=target]:before:inset-x-[4px]",
      "data-[size=target]:before:inset-y-[12px]",
      "data-[size=target]:data-[state=checked]:before:bg-primary",
    );
  });

  it("draws the drawn switch's off state as the library .sw: no border, its own track and thumb", () => {
    render(<Switch aria-label="Monitor E1" size="drawn" />);
    const root = screen.getByRole("switch");
    expect(root).toHaveClass(
      "data-[size=drawn]:data-[state=unchecked]:border-transparent",
      "data-[size=drawn]:data-[state=unchecked]:bg-switch-drawn-track",
    );
    const thumb = root.querySelector('[data-slot="switch-thumb"]');
    if (!(thumb instanceof HTMLElement)) {
      throw new Error("switch thumb not rendered");
    }
    expect(thumb).toHaveClass(
      "group-data-[size=drawn]/switch:data-[state=unchecked]:bg-switch-drawn-thumb",
    );
  });

  it("draws the target switch's off state as the drawn one's", () => {
    render(<Switch aria-label="Monitor season 1" size="target" />);
    expect(screen.getByRole("switch")).toHaveClass(
      "data-[size=target]:data-[state=unchecked]:before:border-transparent",
      "data-[size=target]:data-[state=unchecked]:before:bg-switch-drawn-track",
    );
  });
});
