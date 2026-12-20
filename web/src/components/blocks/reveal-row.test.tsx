import { afterEach, describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { RevealRow } from "@/components/blocks/reveal-row";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("RevealRow (one-time secret reveal shape)", () => {
  it("renders the value read-only with a shown-once warning and an aria-label", () => {
    render(<RevealRow value="tok_abc123" label="API key" />);

    expect(screen.getByLabelText("API key")).toHaveTextContent("tok_abc123");
    expect(screen.getByText(/shown once/)).toBeInTheDocument();
  });

  it("copies via the clipboard API when available", async () => {
    const user = userEvent.setup();
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { clipboard: { writeText } });

    render(<RevealRow value="tok_abc123" label="API key" />);
    await user.click(screen.getByRole("button", { name: /Copy/ }));

    expect(writeText).toHaveBeenCalledWith("tok_abc123");
    expect(await screen.findByText("Copied")).toBeInTheDocument();
  });

  it("falls back to a manual-copy hint when the clipboard API is unavailable", async () => {
    const user = userEvent.setup();
    vi.stubGlobal("navigator", {});

    render(<RevealRow value="tok_abc123" label="API key" />);
    await user.click(screen.getByRole("button", { name: /Copy/ }));

    expect(
      await screen.findByText(/select the value above and copy it manually/),
    ).toBeInTheDocument();
  });
});
