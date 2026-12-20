import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

import { Heading } from "@/components/primitives/heading";

describe("Heading", () => {
  it("renders the semantic heading element for each level", () => {
    const { rerender } = render(<Heading level={1}>One</Heading>);
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("One");

    rerender(<Heading level={2}>Two</Heading>);
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Two");

    rerender(<Heading level={3}>Three</Heading>);
    expect(screen.getByRole("heading", { level: 3 })).toHaveTextContent("Three");

    rerender(<Heading level={4}>Four</Heading>);
    expect(screen.getByRole("heading", { level: 4 })).toHaveTextContent("Four");
  });

  it("applies the named type-scale utility per level", () => {
    const { rerender } = render(<Heading level={1}>Title</Heading>);
    const h1 = screen.getByRole("heading", { level: 1 });
    expect(h1.className).toContain("text-page-title");
    expect(h1.className).toContain("font-semibold");

    rerender(<Heading level={2}>Section</Heading>);
    expect(screen.getByRole("heading", { level: 2 }).className).toContain("text-section");
  });

  it("merges a consumer className last so it can override", () => {
    render(
      <Heading level={2} className="font-normal text-muted-foreground">
        Custom
      </Heading>,
    );
    const h2 = screen.getByRole("heading", { level: 2 });
    // tailwind-merge resolves the font-weight conflict to the consumer's value.
    expect(h2.className).toContain("text-section");
    expect(h2.className).toContain("font-normal");
    expect(h2.className).not.toContain("font-semibold");
    expect(h2.className).toContain("text-muted-foreground");
  });
});
