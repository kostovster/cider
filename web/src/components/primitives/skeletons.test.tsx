import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

import { TableSkeleton, FormSkeleton } from "@/components/primitives/skeletons";

describe("skeletons", () => {
  it("renders a table skeleton matching the requested rows and columns", () => {
    render(<TableSkeleton rows={3} columns={4} />);
    const table = screen.getByTestId("table-skeleton");
    expect(table.querySelectorAll("[data-slot='skeleton']").length).toBe(3 * 4);
  });

  it("uses the cd-shimmer treatment without per-element motion classes", () => {
    render(<FormSkeleton fields={2} />);
    const skeletons = screen
      .getByTestId("form-skeleton")
      .querySelectorAll("[data-slot='skeleton']");
    expect(skeletons.length).toBeGreaterThan(0);
    skeletons.forEach((el) => {
      expect(el.className).toContain("cd-shimmer");
      expect(el.className).not.toContain("motion-reduce:animate-none");
    });
  });
});
