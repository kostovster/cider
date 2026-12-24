import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { SaveBar, type SaveBarProps } from "@/components/blocks/save-bar";

function renderBar(props: Partial<SaveBarProps> = {}) {
  const onSubmit = vi.fn((event: React.SubmitEvent) => event.preventDefault());
  const onDiscard = vi.fn();
  render(
    <form onSubmit={onSubmit}>
      <SaveBar isDirty isSaving={false} error={null} onDiscard={onDiscard} {...props} />
    </form>,
  );
  return { onSubmit, onDiscard };
}

describe("SaveBar", () => {
  it("renders nothing while the form is clean", () => {
    renderBar({ isDirty: false });
    expect(screen.queryByText("Unsaved changes")).not.toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("reads Unsaved changes, Discard and Save while dirty; Save submits and Discard discards", async () => {
    const user = userEvent.setup();
    const { onSubmit, onDiscard } = renderBar();

    expect(screen.getByRole("status")).toHaveTextContent("Unsaved changes");
    await user.click(screen.getByRole("button", { name: "Discard" }));
    expect(onDiscard).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(onSubmit).toHaveBeenCalledTimes(1);
  });

  it("reads Save and restart for a save that restarts cider", () => {
    renderBar({ restarts: true });
    expect(screen.getByRole("button", { name: "Save and restart" })).toBeInTheDocument();
  });

  it("locks both buttons and reads Saving… while a save runs", () => {
    renderBar({ isSaving: true });
    expect(screen.getByRole("status")).toHaveTextContent("Saving…");
    expect(screen.getByRole("button", { name: "Discard" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("shows why the last save failed", () => {
    renderBar({ error: "the server refused the token" });
    expect(screen.getByRole("alert")).toHaveTextContent("the server refused the token");
  });
});
