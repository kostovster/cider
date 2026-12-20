import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Label } from "./label";

describe("Label", () => {
  it("sets the label on the 20 px body line, as the drawn field labels are", () => {
    render(<Label htmlFor="name">Name</Label>);
    const label = screen.getByText("Name");
    expect(label).toHaveClass("text-body", "font-medium");
    expect(label).not.toHaveClass("text-sm");
    expect(label).not.toHaveClass("leading-none");
  });
});
