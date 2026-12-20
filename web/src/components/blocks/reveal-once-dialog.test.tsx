import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { RevealOnceStep, revealLockProps } from "@/components/blocks/reveal-once-dialog";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";

// The dialog's onOpenChange closes on any request, so only revealLockProps
// stand between Esc/overlay/X and a lost secret.
function RevealHarness({ onAcknowledge }: { onAcknowledge: () => void }) {
  const [open, setOpen] = useState(true);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent {...revealLockProps} aria-describedby={undefined}>
        <DialogHeader>
          <DialogTitle>Token issued</DialogTitle>
        </DialogHeader>
        <RevealOnceStep
          secretLabel="API key"
          secret="tok_abc123"
          onAcknowledge={() => {
            onAcknowledge();
            setOpen(false);
          }}
        />
      </DialogContent>
    </Dialog>
  );
}

describe("RevealOnceStep + revealLockProps", () => {
  it("shows the secret with Copy and an acknowledge button, and no close X", () => {
    render(<RevealHarness onAcknowledge={vi.fn()} />);

    const dialog = screen.getByRole("dialog", { name: "Token issued" });
    expect(screen.getByLabelText("API key")).toHaveTextContent("tok_abc123");
    expect(screen.getByRole("button", { name: /Copy/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "I've saved it" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Close" })).not.toBeInTheDocument();
    expect(dialog).toBeInTheDocument();
  });

  it("does not close on Escape", async () => {
    const user = userEvent.setup();
    render(<RevealHarness onAcknowledge={vi.fn()} />);

    await user.keyboard("{Escape}");

    expect(screen.getByRole("dialog", { name: "Token issued" })).toBeInTheDocument();
  });

  it("does not close on an overlay click", async () => {
    // The modal sets pointer-events: none on everything outside the content,
    // which user-event would otherwise refuse to click through.
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    render(<RevealHarness onAcknowledge={vi.fn()} />);

    const overlay = document.querySelector<HTMLElement>('[data-slot="dialog-overlay"]');
    expect(overlay).not.toBeNull();
    await user.click(overlay as HTMLElement);

    expect(screen.getByRole("dialog", { name: "Token issued" })).toBeInTheDocument();
  });

  it("closes only through I've saved it", async () => {
    const user = userEvent.setup();
    const onAcknowledge = vi.fn();
    render(<RevealHarness onAcknowledge={onAcknowledge} />);

    await user.click(screen.getByRole("button", { name: "I've saved it" }));

    expect(onAcknowledge).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});
