import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "./sheet";

// A production release name, extended past 80 characters.
const UNBROKEN_NAME =
  "The_Allergies--Tear_The_Place_Up-JAL395-WEB-2023-OMA-Bonus_Disc_Remastered_Edition";

type Side = "top" | "right" | "bottom" | "left";

function renderSheet(side?: Side) {
  render(
    <Sheet open>
      <SheetContent {...(side ? { side } : {})}>
        <SheetHeader>
          <SheetTitle>Invocation</SheetTitle>
          <SheetDescription>{UNBROKEN_NAME}</SheetDescription>
        </SheetHeader>
      </SheetContent>
    </Sheet>,
  );
  return screen.getByRole("dialog");
}

describe("SheetContent overflow containment", () => {
  it("lets an unbroken name wrap inside the panel", () => {
    expect(UNBROKEN_NAME.length).toBeGreaterThan(80);
    expect(UNBROKEN_NAME).not.toMatch(/\s/);

    // The Sheet is the mobile modal. `wrap-anywhere` (overflow-wrap: anywhere)
    // is inherited, so a token this long breaks AND stops contributing its full
    // width to intrinsic sizing, which is what a nested flex row inside the
    // panel (SheetHeader is routinely `flex-row`) sizes itself from.
    expect(renderSheet()).toHaveClass("wrap-anywhere");
  });

  it("keeps the name readable in full inside the panel", () => {
    renderSheet();
    expect(screen.getByText(UNBROKEN_NAME)).toBeInTheDocument();
  });

  it("keeps the panel's own width unchanged", () => {
    expect(renderSheet("left")).toHaveClass("w-3/4", "sm:max-w-sm");
  });

  it.each<[Side, string[]]>([
    ["right", ["inset-y-0", "right-0", "h-full", "border-l"]],
    ["left", ["inset-y-0", "left-0", "h-full", "border-r"]],
    ["top", ["inset-x-0", "top-0", "h-auto", "border-b"]],
    ["bottom", ["inset-x-0", "bottom-0", "h-auto", "border-t"]],
  ])("keeps the %s variant anchored and sliding as before", (side, anchoring) => {
    const surface = renderSheet(side);
    expect(surface).toHaveClass(...anchoring);
    expect(surface).toHaveClass(
      `data-[state=open]:slide-in-from-${side}`,
      `data-[state=closed]:slide-out-to-${side}`,
      "data-[state=open]:duration-[220ms]",
      "data-[state=closed]:duration-[220ms]",
    );
  });
});

describe("SheetContent safe area", () => {
  it.each<[Side, string[]]>([
    ["right", ["pr-(--inset-right)"]],
    ["left", ["pl-(--inset-left)"]],
    ["top", ["pr-(--inset-right)", "pl-(--inset-left)"]],
    ["bottom", ["pr-(--inset-right)", "pl-(--inset-left)"]],
  ])("pads the %s panel by the side insets of the edges it touches", (side, insets) => {
    expect(renderSheet(side)).toHaveClass(...insets);
  });

  it("keeps the insets beside a caller's p-0", () => {
    render(
      <Sheet open>
        <SheetContent className="p-0">
          <SheetTitle>Queue</SheetTitle>
          <SheetDescription>Live downloads</SheetDescription>
        </SheetContent>
      </Sheet>,
    );
    expect(screen.getByRole("dialog")).toHaveClass("p-0", "pr-(--inset-right)");
  });

  it("moves the right panel's close button clear of the right inset", () => {
    renderSheet("right");
    expect(screen.getByRole("button", { name: "Close" })).toHaveClass(
      "right-[calc(1rem+var(--inset-right))]",
    );
  });
});
