import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { LensChips } from "@/components/blocks/lens-chips";
import {
  CHECKED,
  classesOf,
  expectStateCue,
  expectText,
  surfaceOf,
  UNCHECKED,
} from "@/test/contrast";

const LENSES = [
  { value: "all", label: "All", count: 2539 },
  { value: "missing", label: "Missing", count: 194 },
] as const;

describe("LensChips", () => {
  it("names each lens with its count, thousands separated", () => {
    render(<LensChips label="Show" lenses={LENSES} value="all" onChange={() => {}} />);

    expect(screen.getByRole("radiogroup", { name: "Show" })).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: `All ${(2539).toLocaleString("en")}` })).toBeChecked();
    expect(screen.getByRole("radio", { name: "Missing 194" })).not.toBeChecked();
  });

  it("is 44 px tall below lg and 36 px from it, the selected one filled", () => {
    render(<LensChips label="Show" lenses={LENSES} value="missing" onChange={() => {}} />);

    for (const chip of screen.getAllByRole("radio")) {
      expect(chip).toHaveClass("h-11", "lg:h-9", "data-[state=checked]:bg-foreground");
    }
  });

  it("reports the chosen lens", async () => {
    const onChange = vi.fn();
    render(<LensChips label="Show" lenses={LENSES} value="all" onChange={onChange} />);

    await userEvent.click(screen.getByRole("radio", { name: /Missing/ }));

    expect(onChange).toHaveBeenCalledWith("missing");
  });

  it("sets the selected chip apart by 3:1 and keeps its label and count at AA", () => {
    render(<LensChips label="Show" lenses={LENSES} value="all" onChange={() => {}} />);
    const on = screen.getByRole("radio", { name: /All/ });
    const off = screen.getByRole("radio", { name: /Missing/ });

    expectText("selected chip", classesOf(on), surfaceOf(on), { variants: CHECKED });
    expectText("unselected chip", classesOf(off), surfaceOf(off), { variants: UNCHECKED });
    expectText(
      "unselected count",
      classesOf(off.lastElementChild),
      surfaceOf(off.lastElementChild),
    );
    expectStateCue(
      "lens chip",
      { classes: classesOf(on), variants: CHECKED },
      { classes: classesOf(off), variants: UNCHECKED },
      surfaceOf(on),
    );
  });
});
