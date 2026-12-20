import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { Segment } from "@/components/primitives/segment";
import {
  CHECKED,
  classesOf,
  expectStateCue,
  expectText,
  surfaceOf,
  UNCHECKED,
} from "@/test/contrast";

const OPTIONS = [
  { value: "artists", label: "Artists" },
  { value: "albums", label: "Albums" },
] as const;

describe("Segment", () => {
  it("marks the selected option checked and fills it", () => {
    render(<Segment label="Music view" options={OPTIONS} value="albums" onChange={() => {}} />);

    const group = screen.getByRole("radiogroup", { name: "Music view" });
    expect(group).toBeInTheDocument();
    const albums = screen.getByRole("radio", { name: "Albums" });
    expect(albums).toBeChecked();
    expect(albums).toHaveClass("data-[state=checked]:bg-foreground");
    expect(screen.getByRole("radio", { name: "Artists" })).not.toBeChecked();
  });

  it("fills its row, each option an equal share, when asked to", () => {
    render(
      <Segment label="Music view" options={OPTIONS} value="artists" onChange={() => {}} fill />,
    );

    expect(screen.getByRole("radiogroup", { name: "Music view" })).toHaveClass("flex", "w-full");
    for (const radio of screen.getAllByRole("radio")) {
      expect(radio).toHaveClass("flex-1", "justify-center");
    }
  });

  it("is 44 px tall below lg and 30 px from it", () => {
    render(<Segment label="Music view" options={OPTIONS} value="artists" onChange={() => {}} />);

    for (const radio of screen.getAllByRole("radio")) {
      expect(radio).toHaveClass("h-11", "lg:h-7.5");
    }
  });

  it("reports the chosen option's value", async () => {
    const onChange = vi.fn();
    render(<Segment label="Music view" options={OPTIONS} value="artists" onChange={onChange} />);

    await userEvent.click(screen.getByRole("radio", { name: "Albums" }));

    expect(onChange).toHaveBeenCalledWith("albums");
  });

  it("sets the selected segment apart by 3:1 and keeps both labels at AA in both themes", () => {
    render(<Segment label="Music view" options={OPTIONS} value="artists" onChange={() => {}} />);
    const on = screen.getByRole("radio", { name: "Artists" });
    const off = screen.getByRole("radio", { name: "Albums" });

    expectText("selected segment", classesOf(on), surfaceOf(on), { variants: CHECKED });
    expectText("unselected segment", classesOf(off), surfaceOf(off), { variants: UNCHECKED });
    expectStateCue(
      "segment",
      { classes: classesOf(on), variants: CHECKED },
      { classes: classesOf(off), variants: UNCHECKED },
      surfaceOf(on),
    );
  });
});
