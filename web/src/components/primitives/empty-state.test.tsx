import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";
import { Film } from "lucide-react";

import { EmptyState } from "@/components/primitives/empty-state";

describe("EmptyState", () => {
  it("renders title, description and an optional action", () => {
    render(
      <EmptyState
        icon={Film}
        title="No movies yet"
        description="Add your first title."
        action={<button type="button">Add movie</button>}
      />,
    );
    expect(screen.getByText("No movies yet")).toBeInTheDocument();
    expect(screen.getByText("Add your first title.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add movie" })).toBeInTheDocument();
  });

  it("uses a dashed border for the first-run variant", () => {
    const { container } = render(
      <EmptyState icon={Film} title="No movies yet" variant="first-run" />,
    );
    expect(container.firstChild).toHaveClass("border-dashed");
  });

  it("uses a calm neutral border for the zero-results variant", () => {
    const { container } = render(
      <EmptyState icon={Film} title="No movies match these filters" variant="zero-results" />,
    );
    expect(container.firstChild).not.toHaveClass("border-dashed");
  });

  it("renders on a raised card background", () => {
    const { container } = render(<EmptyState icon={Film} title="No movies yet" />);
    expect(container.firstChild).toHaveClass("bg-card");
  });

  it("renders the description at the 13px design size", () => {
    render(<EmptyState icon={Film} title="No movies yet" description="Add a title." />);
    expect(screen.getByText("Add a title.")).toHaveClass("text-[13px]");
  });

  it("strengthens the dashed border for the first-run variant", () => {
    const { container } = render(
      <EmptyState icon={Film} title="No movies yet" variant="first-run" />,
    );
    expect(container.firstChild).toHaveClass("border-input");
  });
});
