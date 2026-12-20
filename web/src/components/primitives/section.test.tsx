import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

import { Section } from "@/components/primitives/section";

describe("Section", () => {
  it("renders the heading and body", () => {
    render(
      <Section title="Recently imported">
        <p>body content</p>
      </Section>,
    );
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Recently imported");
    expect(screen.getByText("body content")).toBeInTheDocument();
  });

  it("renders the band label at the 15px/600 DS size", () => {
    render(
      <Section title="Files">
        <div />
      </Section>,
    );
    const label = screen.getByRole("heading", { level: 2 });
    expect(label.className).toContain("text-[15px]");
    expect(label.className).toContain("font-semibold");
  });

  function bandRow(): HTMLElement {
    const row = screen.getByRole("heading", { level: 2 }).parentElement;
    if (!(row instanceof HTMLElement)) {
      throw new Error("section band row not found");
    }
    return row;
  }

  it("applies the DS band top-rule by default", () => {
    render(
      <Section title="Files">
        <div />
      </Section>,
    );
    const row = bandRow();
    expect(row.className).toContain("border-t");
    expect(row.className).toContain("border-border");
    expect(row.className).toContain("pt-5");
    expect(row.className).toContain("mt-7");
  });

  it("drops the band top-rule when flush", () => {
    render(
      <Section title="Files" flush>
        <div />
      </Section>,
    );
    const row = bandRow();
    expect(row.className).not.toContain("border-t");
    expect(row.className).not.toContain("pt-5");
  });

  it("renders the optional right-aligned action", () => {
    render(
      <Section title="Queue" action={<button type="button">View all</button>}>
        <div />
      </Section>,
    );
    expect(screen.getByRole("button", { name: "View all" })).toBeInTheDocument();
  });

  it("omits the action slot when none is given", () => {
    render(
      <Section title="Queue">
        <div />
      </Section>,
    );
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });
});
