import { afterEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import type { IndexLetter } from "@/lib/letters";
import { AzIndex, LetterSections } from "@/components/blocks/az-index";

const PRESENT: ReadonlySet<IndexLetter> = new Set(["#", "A", "M"]);

afterEach(() => {
  vi.restoreAllMocks();
});

describe("AzIndex", () => {
  it("draws every letter, # first, as one exempt 20 px strip", () => {
    render(<AzIndex present={PRESENT} onSelect={() => {}} />);

    const strip = screen.getByRole("navigation", { name: "Jump to letter" });
    expect(strip).toHaveAttribute("data-visual-exempt");
    expect(strip).toHaveClass("w-[20px]");
    const letters = within(strip).getAllByRole("button");
    expect(letters).toHaveLength(27);
    expect(letters[0]).toHaveAccessibleName("Numbers and symbols");
    expect(letters[26]).toHaveAccessibleName("Z");
  });

  it("selects a letter that has a section", async () => {
    const onSelect = vi.fn();
    render(<AzIndex present={PRESENT} onSelect={onSelect} />);

    await userEvent.click(screen.getByRole("button", { name: "M" }));

    expect(onSelect).toHaveBeenLastCalledWith("M");
  });

  it("selects the next letter with a section, else the one before", async () => {
    const onSelect = vi.fn();
    render(<AzIndex present={PRESENT} onSelect={onSelect} />);

    await userEvent.click(screen.getByRole("button", { name: "C" }));
    expect(onSelect).toHaveBeenLastCalledWith("M");

    await userEvent.click(screen.getByRole("button", { name: "X" }));
    expect(onSelect).toHaveBeenLastCalledWith("M");
  });

  it("selects the letter under the finger as it drags", () => {
    // M is the 14th entry: # then A to M.
    const onSelect = vi.fn();
    render(<AzIndex present={new Set(INDEX)} onSelect={onSelect} />);
    const strip = screen.getByRole("navigation", { name: "Jump to letter" });
    vi.spyOn(strip, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 100, 20, 432));
    vi.spyOn(strip, "hasPointerCapture").mockReturnValue(true);

    fireEvent.pointerDown(strip, { pointerId: 1, pointerType: "touch", clientY: 100 + 16 * 1 + 4 });
    expect(onSelect).toHaveBeenLastCalledWith("A");
    fireEvent.pointerMove(strip, {
      pointerId: 1,
      pointerType: "touch",
      clientY: 100 + 16 * 13 + 4,
    });
    expect(onSelect).toHaveBeenLastCalledWith("M");
    fireEvent.pointerMove(strip, { pointerId: 1, pointerType: "touch", clientY: 900 });
    expect(onSelect).toHaveBeenLastCalledWith("Z");
  });
});

const INDEX: IndexLetter[] = ["#", ..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"] as IndexLetter[];

describe("LetterSections", () => {
  const groups = [
    { letter: "#" as const, items: ["2 Bears"] },
    { letter: "A" as const, items: ["Actraiser", "Adam F"] },
  ];

  it("heads each letter's rows and scrolls to a letter from the strip", async () => {
    const scrolled: string[] = [];
    vi.spyOn(Element.prototype, "scrollIntoView").mockImplementation(function (this: Element) {
      scrolled.push(this.textContent ?? "");
    });
    render(
      <LetterSections label="Artists" groups={groups} renderRow={(n) => <li key={n}>{n}</li>} />,
    );

    expect(screen.getByRole("heading", { name: "#" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "A" })).toBeInTheDocument();
    expect(screen.getAllByRole("listitem").map((li) => li.textContent)).toEqual([
      "2 Bears",
      "Actraiser",
      "Adam F",
    ]);

    await userEvent.click(screen.getByRole("button", { name: "B" }));

    expect(scrolled).toEqual(["A"]);
  });
});
