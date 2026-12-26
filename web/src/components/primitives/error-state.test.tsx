import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { ErrorState } from "@/components/primitives/error-state";

describe("ErrorState", () => {
  it("renders the message inside an alert region", () => {
    render(<ErrorState message="Failed to load movies." onRetry={() => {}} />);
    expect(screen.getByRole("alert")).toHaveTextContent("Failed to load movies.");
  });

  it("renders a default bold title above the muted message", () => {
    render(<ErrorState message="zamunda timed out." onRetry={() => {}} />);
    const heading = screen.getByText("Something went wrong");
    expect(heading).toHaveClass("text-body");
    expect(heading).toHaveClass("font-semibold");
    const detail = screen.getByText("zamunda timed out.");
    expect(detail).toHaveClass("text-[13px]");
    expect(detail).toHaveClass("text-muted-foreground");
  });

  it("renders a caller-supplied title above the message", () => {
    render(
      <ErrorState
        title="Couldn't reach the indexer"
        message="zamunda timed out after 10s."
        onRetry={() => {}}
      />,
    );
    expect(screen.getByText("Couldn't reach the indexer")).toHaveClass("font-semibold");
    expect(screen.getByText("zamunda timed out after 10s.")).toHaveClass("text-muted-foreground");
  });

  it("calls onRetry when the retry button is pressed", async () => {
    const onRetry = vi.fn();
    render(<ErrorState message="boom" onRetry={onRetry} />);
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("supports a custom retry label", () => {
    render(<ErrorState message="boom" onRetry={() => {}} retryLabel="Try again" />);
    expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
  });

  it("renders on a raised card with a soft-tint failed border", () => {
    render(<ErrorState message="boom" onRetry={() => {}} />);
    const region = screen.getByRole("alert");
    expect(region).toHaveClass("bg-card");
    expect(region).toHaveClass("border-status-failed-soft");
  });

  it("keeps retry as a neutral outline recovery button at 13px", () => {
    render(<ErrorState message="boom" onRetry={() => {}} />);
    const retry = screen.getByRole("button", { name: "Retry" });
    expect(retry).toHaveClass("border-input");
    expect(retry).toHaveClass("bg-transparent");
    expect(retry).toHaveClass("text-[0.8125rem]");
  });
});
