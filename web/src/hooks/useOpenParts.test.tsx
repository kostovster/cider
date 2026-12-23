import { describe, expect, it } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { useOpenParts } from "@/hooks/useOpenParts";
import { renderWithProviders } from "@/test/render";
import { Where } from "@/test/where";

function Part({ name }: { name: string }) {
  const { isOpen, setOpen } = useOpenParts();
  const open = isOpen(name);
  return (
    <button type="button" aria-expanded={open} onClick={() => setOpen(name, !open)}>
      {name}
    </button>
  );
}

function renderParts(entry: string) {
  renderWithProviders(
    <>
      <Part name="past" />
      <Part name="after" />
      <Where />
    </>,
    [entry],
  );
  return userEvent.setup();
}

describe("useOpenParts", () => {
  it("opens the parts the address names, a name it does not know aside", () => {
    renderParts("/?open=after,gone");
    expect(screen.getByRole("button", { name: "past" })).toHaveAttribute("aria-expanded", "false");
    expect(screen.getByRole("button", { name: "after" })).toHaveAttribute("aria-expanded", "true");
  });

  it("writes what is opened and closed beside the other parameters, with replace", async () => {
    const user = renderParts("/?lens=movies");
    await user.click(screen.getByRole("button", { name: "past" }));
    await user.click(screen.getByRole("button", { name: "after" }));
    expect(screen.getByTestId("where")).toHaveTextContent("?lens=movies&open=past%2Cafter REPLACE");

    await user.click(screen.getByRole("button", { name: "past" }));
    await user.click(screen.getByRole("button", { name: "after" }));
    expect(screen.getByTestId("where")).toHaveTextContent("?lens=movies REPLACE");
  });
});
