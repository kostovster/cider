import { useState } from "react";
import { describe, expect, it } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link } from "react-router";

import { renderWithProviders } from "@/test/render";
import { Location } from "@/test/where";
import { useGuardedClose, useReturnFocus } from "@/components/primitives/guarded-dialog";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";

function UserEditor({ guarded = false }: { guarded?: boolean }) {
  const [open, setOpen] = useState(true);
  const [name, setName] = useState("");
  const close = useGuardedClose({
    isDirty: name !== "",
    onClose: () => setOpen(false),
    ...(guarded ? { guardId: "access.users" as const, guardLabel: "User" } : {}),
  });
  return (
    <>
      <Dialog open={open} onOpenChange={close.onOpenChange}>
        <DialogContent {...close.contentProps}>
          <DialogHeader>
            <DialogTitle>Edit user</DialogTitle>
            <DialogDescription>Change the username.</DialogDescription>
          </DialogHeader>
          <label>
            Username
            <input value={name} onChange={(e) => setName(e.target.value)} />
          </label>
          <Button type="button" variant="outline" onClick={close.requestClose}>
            Cancel
          </Button>
          {guarded ? <Link to="/elsewhere">Leave</Link> : null}
        </DialogContent>
      </Dialog>
      {close.discardDialog}
      {guarded ? <Link to="/elsewhere">Leave page</Link> : null}
      {guarded ? <Location /> : null}
    </>
  );
}

function editor(): HTMLElement {
  return screen.getByRole("dialog", { name: "Edit user" });
}

async function makeDirty(user: ReturnType<typeof userEvent.setup>): Promise<void> {
  await user.type(screen.getByLabelText("Username"), "kira");
}

// Radix handles Escape from a document listener, and the discard prompt it
// opens finishes mounting in a microtask. user-event's own act() scope ends
// before that, and nesting it in act() trips React's act-environment check,
// so the key goes through fireEvent inside an async act().
async function pressEscapeOnDirty(): Promise<void> {
  await act(async () => {
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
  });
}

function overlay(): Element {
  const element = document.querySelector('[data-slot="dialog-overlay"]');
  if (!element) {
    throw new Error("dialog overlay is not mounted");
  }
  return element;
}

describe("useGuardedClose", () => {
  it("closes at once on Esc while clean", async () => {
    const user = userEvent.setup();
    render(<UserEditor />);

    await user.keyboard("{Escape}");

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("asks before Esc closes a dirty dialog, and Keep editing keeps the edit", async () => {
    const user = userEvent.setup();
    render(<UserEditor />);
    await makeDirty(user);

    await pressEscapeOnDirty();
    await user.click(await screen.findByRole("button", { name: "Keep editing" }));

    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Discard changes?" })).not.toBeInTheDocument(),
    );
    expect(editor()).toBeInTheDocument();
    expect(screen.getByLabelText("Username")).toHaveValue("kira");
  });

  it("closes a dirty dialog once the user chooses Discard", async () => {
    const user = userEvent.setup();
    render(<UserEditor />);
    await makeDirty(user);

    await pressEscapeOnDirty();
    await user.click(await screen.findByRole("button", { name: "Discard" }));

    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: "Edit user" })).not.toBeInTheDocument(),
    );
  });

  it("asks before an overlay click closes a dirty dialog", async () => {
    const user = userEvent.setup();
    render(<UserEditor />);
    await makeDirty(user);

    await user.click(overlay());

    expect(await screen.findByRole("dialog", { name: "Discard changes?" })).toBeInTheDocument();
    // The prompt is modal and hides the editor from the accessibility tree, so
    // the editor is found by its field's value.
    expect(screen.getByDisplayValue("kira")).toBeInTheDocument();
  });

  it("asks before the close button closes a dirty dialog", async () => {
    const user = userEvent.setup();
    render(<UserEditor />);
    await makeDirty(user);

    await user.click(screen.getByRole("button", { name: "Close" }));

    expect(await screen.findByRole("dialog", { name: "Discard changes?" })).toBeInTheDocument();
  });

  it("asks before Cancel closes a dirty dialog", async () => {
    const user = userEvent.setup();
    render(<UserEditor />);
    await makeDirty(user);

    await user.click(screen.getByRole("button", { name: "Cancel" }));

    expect(await screen.findByRole("dialog", { name: "Discard changes?" })).toBeInTheDocument();
  });

  it("with a guard id, a route change from the dirty dialog hits the unsaved-changes guard", async () => {
    const user = userEvent.setup();
    renderWithProviders(<UserEditor guarded />, ["/admin/settings/access"]);
    await makeDirty(user);

    await user.click(screen.getByRole("link", { name: "Leave" }));

    expect(
      await screen.findByRole("dialog", { name: "Discard unsaved changes?" }),
    ).toHaveTextContent("You have unsaved changes in: User.");
  });

  it("with a guard id, a dialog closed by Discard no longer holds the route", async () => {
    const user = userEvent.setup();
    renderWithProviders(<UserEditor guarded />, ["/admin/settings/access"]);
    await makeDirty(user);

    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await user.click(await screen.findByRole("button", { name: "Discard" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await user.click(screen.getByRole("link", { name: "Leave page" }));

    await waitFor(() => expect(screen.getByTestId("location")).toHaveTextContent("/elsewhere"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});

describe("useReturnFocus", () => {
  function MenuOpenedEditor() {
    const [open, setOpen] = useState(false);
    const returnFocus = useReturnFocus<HTMLButtonElement>();
    return (
      <>
        <button type="button" ref={returnFocus.ref}>
          Actions
        </button>
        {open ? null : (
          <button type="button" onClick={() => setOpen(true)}>
            Edit
          </button>
        )}
        <Dialog open={open} onOpenChange={setOpen}>
          <DialogContent onCloseAutoFocus={returnFocus.onCloseAutoFocus}>
            <DialogTitle>Edit user</DialogTitle>
            <DialogDescription>Change the username.</DialogDescription>
          </DialogContent>
        </Dialog>
      </>
    );
  }

  it("returns focus to the stable element once the opener has unmounted", async () => {
    const user = userEvent.setup();
    render(<MenuOpenedEditor />);

    await user.click(screen.getByRole("button", { name: "Edit" }));
    await screen.findByRole("dialog", { name: "Edit user" });
    await user.keyboard("{Escape}");

    await waitFor(() => expect(screen.getByRole("button", { name: "Actions" })).toHaveFocus());
  });
});
