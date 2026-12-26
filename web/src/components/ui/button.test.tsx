import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Button } from "./button";

describe("Button DS variant treatments", () => {
  it("renders destructive as a status-failed soft tint with colored text, not solid red", () => {
    render(<Button variant="destructive">Delete</Button>);
    const button = screen.getByRole("button", { name: "Delete" });
    expect(button).toHaveClass("bg-status-failed-soft", "text-status-failed", "font-semibold");
    expect(button.className).not.toContain("bg-destructive");
    expect(button.className).not.toContain("text-white");
  });

  it("labels the default button at weight 500, as the drawn .btn", () => {
    render(<Button>Test</Button>);
    const button = screen.getByRole("button", { name: "Test" });
    expect(button).toHaveClass("bg-primary", "font-medium");
    expect(button).not.toHaveClass("font-semibold");
  });

  it("rests ghost in --foreground, as the drawn .btn.ghost", () => {
    render(<Button variant="ghost">Cancel</Button>);
    const button = screen.getByRole("button", { name: "Cancel" });
    expect(button).toHaveClass("text-foreground");
    expect(button).not.toHaveClass("text-muted-foreground");
  });

  it("renders outline transparent on the input line with no shadow", () => {
    render(<Button variant="outline">Browse</Button>);
    const button = screen.getByRole("button", { name: "Browse" });
    expect(button).toHaveClass("border-input", "bg-transparent");
    expect(button.className).not.toContain("shadow-xs");
  });

  it("fills an outline or ghost menu trigger while its menu is open, as the drawn open trigger", () => {
    for (const variant of ["outline", "ghost"] as const) {
      const { unmount } = render(
        <Button variant={variant} aria-haspopup="menu" aria-expanded>
          Add client
        </Button>,
      );
      expect(screen.getByRole("button", { name: "Add client" })).toHaveClass(
        "aria-[haspopup=menu]:aria-expanded:bg-accent",
      );
      unmount();
    }
  });

  it("renders secondary on the secondary surface", () => {
    render(<Button variant="secondary">More</Button>);
    expect(screen.getByRole("button", { name: "More" })).toHaveClass("bg-secondary");
  });

  it("renders link text in the link colour", () => {
    render(<Button variant="link">Open</Button>);
    expect(screen.getByRole("button", { name: "Open" })).toHaveClass("text-link");
  });

  it("gives the sm size a 6px radius and 12px font", () => {
    render(<Button size="sm">Small</Button>);
    expect(screen.getByRole("button", { name: "Small" })).toHaveClass("rounded-sm", "text-xs");
  });

  it("bumps the lg size font to 15px, in rem so it grows with the text size", () => {
    render(<Button size="lg">Large</Button>);
    expect(screen.getByRole("button", { name: "Large" })).toHaveClass("text-[0.9375rem]");
  });

  it("uses the DS base metrics: a 13px label in rem, so it grows with the text size, and a 17px default glyph", () => {
    render(<Button>Go</Button>);
    const button = screen.getByRole("button", { name: "Go" });
    expect(button).toHaveClass("text-[0.8125rem]");
    expect(button.className).toContain("size-[17px]");
  });

  it("sizes the icon-lg button to 38px", () => {
    render(<Button size="icon-lg" aria-label="More" />);
    expect(screen.getByRole("button", { name: "More" })).toHaveClass("size-[38px]");
  });
});
