import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Input } from "./input";
import { Textarea } from "./textarea";

describe("Input/Textarea DS form-controls fidelity", () => {
  it("outlines the input with the --input line", () => {
    render(<Input aria-label="Text input" />);
    const input = screen.getByRole("textbox");
    expect(input).toHaveClass("border-input");
  });

  it("leaves the input unfilled in both themes", () => {
    render(<Input aria-label="Text input" />);
    const input = screen.getByRole("textbox");
    const classes = input.className.split(/\s+/);
    expect(classes).toContain("bg-transparent");
    expect(classes).not.toContain("bg-input");
    expect(classes).not.toContain("dark:bg-input/30");
  });

  it("outlines the textarea the same way, unfilled", () => {
    render(<Textarea aria-label="Textarea" />);
    const textarea = screen.getByRole("textbox");
    expect(textarea).toHaveClass("border-input", "bg-transparent");
    const classes = textarea.className.split(/\s+/);
    expect(classes).not.toContain("bg-input");
  });

  it("draws the input without a shadow, as the drawn field is", () => {
    render(<Input aria-label="Text input" />);
    expect(screen.getByRole("textbox")).not.toHaveClass("shadow-xs");
  });

  it("is 44 px with 16/24 text below lg and 36 px with 14/20 text from lg", () => {
    render(<Input aria-label="Text input" />);
    const input = screen.getByRole("textbox");
    expect(input).toHaveClass("h-11", "text-body-m", "lg:h-9", "lg:text-body");
    expect(input).not.toHaveClass("py-[9px]");
  });

  it("draws the textarea without a shadow, on the input's text sizes", () => {
    render(<Textarea aria-label="Textarea" />);
    const textarea = screen.getByRole("textbox");
    expect(textarea).not.toHaveClass("shadow-xs");
    expect(textarea).toHaveClass("text-body-m", "lg:text-body");
  });
});
