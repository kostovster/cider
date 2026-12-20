import { describe, expect, it } from "vitest";
import { render } from "@testing-library/react";

import { Skeleton } from "@/components/ui/skeleton";

describe("Skeleton", () => {
  it("carries the cdShimmer treatment and no longer pulses", () => {
    const { container } = render(<Skeleton />);
    const el = container.querySelector('[data-slot="skeleton"]');
    expect(el).not.toBeNull();
    expect(el?.className).toContain("cd-shimmer");
    expect(el?.className).not.toContain("animate-pulse");
  });

  it("merges caller classes over the base without reintroducing the pulse", () => {
    const { container } = render(
      <Skeleton className="h-24 rounded-lg border border-border bg-card" />,
    );
    const el = container.querySelector('[data-slot="skeleton"]');
    expect(el?.className).toContain("cd-shimmer");
    expect(el?.className).toContain("bg-card");
    expect(el?.className).not.toContain("animate-pulse");
  });
});
