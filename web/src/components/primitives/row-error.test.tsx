import { describe, expect, it } from "vitest";
import { render, screen } from "@testing-library/react";

import { ApiError } from "@/lib/api";
import { RowError } from "@/components/primitives/row-error";

describe("RowError", () => {
  it("says the server's message for an API error", () => {
    render(<RowError error={new ApiError(409, "conflict", "Already paused")} fallback="Failed." />);
    expect(screen.getByRole("alert")).toHaveTextContent("Already paused");
  });

  it("says the fallback for any other error", () => {
    render(<RowError error={new TypeError("network")} fallback="The client did not answer." />);
    expect(screen.getByRole("alert")).toHaveTextContent("The client did not answer.");
  });
});
