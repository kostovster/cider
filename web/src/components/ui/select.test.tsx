import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Select, SelectTrigger, SelectValue } from "./select";

function renderTrigger() {
  render(
    <Select>
      <SelectTrigger aria-label="Library">
        <SelectValue />
      </SelectTrigger>
    </Select>,
  );
  return screen.getByRole("combobox", { name: "Library" });
}

describe("SelectTrigger", () => {
  it("draws the trigger without a shadow, as the drawn select is", () => {
    expect(renderTrigger()).not.toHaveClass("shadow-xs");
  });

  it("is 44 px with 16/24 text below lg and 36 px with 14/20 text from lg", () => {
    const trigger = renderTrigger();
    expect(trigger).toHaveClass(
      "data-[size=default]:h-11",
      "text-body-m",
      "lg:data-[size=default]:h-9",
      "lg:text-body",
    );
    expect(trigger).not.toHaveClass("data-[size=default]:h-9");
  });

  it("draws the chevron in full --muted-foreground, as the drawn .select svg", () => {
    const trigger = renderTrigger();
    expect(trigger).toHaveClass("[&_svg:not([class*='text-'])]:text-muted-foreground");
    const chevron = trigger.querySelector("svg");
    expect(chevron).toHaveClass("size-4");
    expect(chevron?.getAttribute("class")).not.toMatch(/(^|\s)opacity-/);
  });
});
