import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Checkbox } from "./checkbox";

describe("Checkbox DS form-controls fidelity", () => {
  it("renders the .cb 20px box with a 4px radius", () => {
    render(<Checkbox aria-label="Monitored" />);
    const box = screen.getByRole("checkbox");
    expect(box).toHaveClass("size-5", "rounded-[4px]");
    expect(box.className).not.toContain("size-4");
    expect(box.className).not.toContain("rounded-[6px]");
  });

  it("draws a 1.5px ring outline on no fill at rest, with no shadow", () => {
    render(<Checkbox aria-label="Monitored" />);
    const box = screen.getByRole("checkbox");
    expect(box).toHaveClass("bg-transparent", "border-[1.5px]", "border-ring");
    expect(box.className).not.toContain("bg-input");
    expect(box.className).not.toMatch(/(^|\s)shadow-/);
  });

  it("draws the check at the .cb 14px", () => {
    render(<Checkbox aria-label="Monitored" defaultChecked />);
    const check = screen.getByRole("checkbox").querySelector("svg");
    expect(check).toHaveClass("size-3.5", "stroke-[3]");
  });

  it("fills with the link color and a background-colored check when checked", () => {
    render(<Checkbox aria-label="Monitored" defaultChecked />);
    const box = screen.getByRole("checkbox");
    expect(box).toHaveClass("data-[state=checked]:bg-link", "data-[state=checked]:text-background");
    expect(box.className).not.toContain("bg-primary");
  });
});
