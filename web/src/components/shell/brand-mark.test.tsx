import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

import { BrandMark } from "@/components/shell/brand-mark";

describe("BrandMark", () => {
  it("is one image named cider, with no text of its own to read twice", () => {
    render(<BrandMark />);

    const logo = screen.getByRole("img", { name: "cider" });
    expect(logo).toBeVisible();
    expect(logo.textContent).toBe("");
  });
});
