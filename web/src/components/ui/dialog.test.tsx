import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./dialog";

// A production release name, extended past 80 characters.
const UNBROKEN_NAME =
  "The_Allergies--Tear_The_Place_Up-JAL395-WEB-2023-OMA-Bonus_Disc_Remastered_Edition";

describe("Dialog chrome bands", () => {
  it("applies the header band by default", () => {
    const { container } = render(<DialogHeader>Header</DialogHeader>);
    const header = container.querySelector('[data-slot="dialog-header"]');
    expect(header).toHaveClass("-m-6", "border-b", "rounded-t-lg");
  });

  it("omits the header band when chrome is false", () => {
    const { container } = render(<DialogHeader chrome={false}>Header</DialogHeader>);
    const header = container.querySelector('[data-slot="dialog-header"]');
    expect(header?.className).not.toContain("-m-6");
    expect(header?.className).not.toContain("border-b");
  });

  it("applies the recessed footer band by default", () => {
    const { container } = render(<DialogFooter>Footer</DialogFooter>);
    const footer = container.querySelector('[data-slot="dialog-footer"]');
    expect(footer).toHaveClass("-m-6", "border-t", "bg-card", "rounded-b-lg");
  });

  it("omits the footer band when chrome is false", () => {
    const { container } = render(<DialogFooter chrome={false}>Footer</DialogFooter>);
    const footer = container.querySelector('[data-slot="dialog-footer"]');
    expect(footer?.className).not.toContain("-m-6");
    expect(footer?.className).not.toContain("bg-card");
  });
});

describe("DialogContent overflow containment", () => {
  function renderWithLongName() {
    render(
      <Dialog open>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Grab release?</DialogTitle>
            <DialogDescription>{UNBROKEN_NAME}</DialogDescription>
          </DialogHeader>
        </DialogContent>
      </Dialog>,
    );
    return screen.getByRole("dialog");
  }

  it("lets an unbroken name wrap and its grid child shrink below that name", () => {
    expect(UNBROKEN_NAME.length).toBeGreaterThan(80);
    expect(UNBROKEN_NAME).not.toMatch(/\s/);
    const surface = renderWithLongName();

    // `wrap-anywhere` (overflow-wrap: anywhere) is inherited, so a token this
    // long breaks AND stops contributing its full width to intrinsic sizing;
    // `[&>*]:min-w-0` drops the grid children's automatic min-width so they
    // shrink to the surface instead of the token.
    expect(surface).toHaveClass("wrap-anywhere", "[&>*]:min-w-0");
  });

  it("keeps the name readable in full inside the dialog", () => {
    renderWithLongName();
    expect(screen.getByText(UNBROKEN_NAME)).toBeInTheDocument();
  });

  it("keeps the surface's own width caps unchanged", () => {
    const surface = renderWithLongName();
    expect(surface).toHaveClass("w-full", "max-w-[calc(100%-32px)]", "sm:max-w-lg");
  });
});

describe("DialogContent scrollBody", () => {
  function renderDialog(scrollBody?: boolean) {
    render(
      <Dialog open>
        <DialogContent {...(scrollBody === undefined ? {} : { scrollBody })}>
          <DialogHeader>
            <DialogTitle>Edit indexer</DialogTitle>
            <DialogDescription>Connection details</DialogDescription>
          </DialogHeader>
          <DialogBody>
            <p>A long form</p>
          </DialogBody>
          <DialogFooter>
            <button type="button">Save</button>
          </DialogFooter>
        </DialogContent>
      </Dialog>,
    );
    const surface = screen.getByRole("dialog");
    const body = screen.getByText("A long form").parentElement as HTMLElement;
    return { surface, body };
  }

  it("caps the surface to the viewport and scrolls only the body", () => {
    const { surface, body } = renderDialog(true);
    expect(surface).toHaveClass("max-h-[90dvh]", "flex", "flex-col", "overflow-hidden");
    expect(surface).not.toHaveClass("grid");
    expect(body).toHaveAttribute("data-slot", "dialog-body");
    expect(body).toHaveClass("min-h-0", "flex-1", "overflow-y-auto");
  });

  it("keeps the header, footer and close button outside the scroller", () => {
    const { surface } = renderDialog(true);
    const scrollers = surface.querySelectorAll(".overflow-y-auto");
    expect(scrollers).toHaveLength(1);
    const scroller = scrollers[0]!;
    expect(scroller).toHaveTextContent("A long form");

    const header = surface.querySelector('[data-slot="dialog-header"]');
    const footer = surface.querySelector('[data-slot="dialog-footer"]');
    const close = screen.getByRole("button", { name: "Close" });
    for (const fixed of [header, footer, close]) {
      expect(fixed?.parentElement).toBe(surface);
      expect(scroller.contains(fixed)).toBe(false);
    }
  });

  it("lets a form wrapping the body and footer shrink so the body scrolls", () => {
    render(
      <Dialog open>
        <DialogContent scrollBody>
          <DialogHeader>
            <DialogTitle>New user</DialogTitle>
            <DialogDescription>Invite someone to cider.</DialogDescription>
          </DialogHeader>
          <form>
            <DialogBody>
              <p>A long form</p>
            </DialogBody>
            <DialogFooter>
              <button type="submit">Create</button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>,
    );
    // A block form keeps `min-height: auto` as a flex item and never shrinks,
    // so the body inside it would not scroll and the footer would be clipped.
    expect(screen.getByRole("dialog")).toHaveClass(
      "[&>form]:flex",
      "[&>form]:min-h-0",
      "[&>form]:flex-col",
    );
  });

  it("leaves a dialog without scrollBody unchanged", () => {
    const { surface } = renderDialog();
    expect(surface).toHaveClass("grid");
    for (const scrollClass of ["max-h-[90dvh]", "flex-col", "overflow-hidden"]) {
      expect(surface).not.toHaveClass(scrollClass);
    }
  });
});
