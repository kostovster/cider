import { useState } from "react";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "@/components/ui/sheet";

const SURFACES = {
  dialog: { Root: Dialog, Content: DialogContent, Title: DialogTitle, Line: DialogDescription },
  sheet: { Root: Sheet, Content: SheetContent, Title: SheetTitle, Line: SheetDescription },
} as const;

function Page({
  surface = "dialog",
  onCloseAutoFocus,
}: {
  surface?: keyof typeof SURFACES;
  onCloseAutoFocus?: (event: Event) => void;
}) {
  const [open, setOpen] = useState(false);
  const [row, setRow] = useState(true);
  const { Root, Content, Title, Line } = SURFACES[surface];
  return (
    <>
      <h1 tabIndex={-1}>Page</h1>
      <button type="button">First</button>
      {row ? (
        <button type="button" onClick={() => setOpen(true)}>
          Open
        </button>
      ) : null}
      <DropdownMenu>
        <DropdownMenuTrigger>More</DropdownMenuTrigger>
        <DropdownMenuContent>
          <DropdownMenuItem onSelect={() => setOpen(true)}>Edit</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      <Root open={open} onOpenChange={setOpen}>
        <Content {...(onCloseAutoFocus ? { onCloseAutoFocus } : {})}>
          <Title>Releases</Title>
          <Line>Best match first</Line>
          <input aria-label="Name" autoFocus />
          <button type="button" onClick={() => setRow(false)}>
            Remove the row
          </button>
        </Content>
      </Root>
    </>
  );
}

function OpenedByKey() {
  const [open, setOpen] = useState(true);
  return (
    <>
      <h1 tabIndex={-1}>Page</h1>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent>
          <DialogTitle>Command palette</DialogTitle>
          <DialogDescription>Search your library</DialogDescription>
        </DialogContent>
      </Dialog>
    </>
  );
}

async function close(user: ReturnType<typeof userEvent.setup>) {
  await screen.findByRole("dialog");
  await user.keyboard("{Escape}");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
}

afterEach(() => window.history.replaceState(null, "", "/"));

describe("what a closed dialog gives the focus", () => {
  it.each(["dialog", "sheet"] as const)("is the button that opened the %s", async (surface) => {
    const user = userEvent.setup();
    render(<Page surface={surface} />);

    await user.click(screen.getByRole("button", { name: "Open" }));
    await close(user);

    await waitFor(() => expect(screen.getByRole("button", { name: "Open" })).toHaveFocus());
  });

  it("is that button in a browser that gives a pressed one no focus", async () => {
    const user = userEvent.setup();
    render(<Page />);

    fireEvent.click(screen.getByRole("button", { name: "Open" }));
    await close(user);

    await waitFor(() => expect(screen.getByRole("button", { name: "Open" })).toHaveFocus());
  });

  it("is the menu's button when an item of the menu opened it", async () => {
    const user = userEvent.setup();
    render(<Page />);

    await user.click(screen.getByRole("button", { name: "More" }));
    await user.click(await screen.findByRole("menuitem", { name: "Edit" }));
    await close(user);

    await waitFor(() => expect(screen.getByRole("button", { name: "More" })).toHaveFocus());
  });

  it("is the control used before it when that button is gone", async () => {
    const user = userEvent.setup();
    render(<Page />);

    await user.click(screen.getByRole("button", { name: "First" }));
    await user.click(screen.getByRole("button", { name: "Open" }));
    await user.click(await screen.findByRole("button", { name: "Remove the row" }));
    await close(user);

    await waitFor(() => expect(screen.getByRole("button", { name: "First" })).toHaveFocus());
  });

  it("is what the caller chose", async () => {
    const user = userEvent.setup();
    const first = () => screen.getByRole("button", { name: "First" });
    render(
      <Page
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          first().focus();
        }}
      />,
    );

    await user.click(screen.getByRole("button", { name: "Open" }));
    await close(user);

    await waitFor(() => expect(first()).toHaveFocus());
  });

  it("is what took it before the dialog was gone", async () => {
    const user = userEvent.setup();
    const closed = vi.fn(() => screen.getByRole("heading", { name: "Page" }).focus());
    render(<Page onCloseAutoFocus={closed} />);

    await user.click(screen.getByRole("button", { name: "Open" }));
    await close(user);
    await waitFor(() => expect(closed).toHaveBeenCalled());

    expect(screen.getByRole("heading", { name: "Page" })).toHaveFocus();
  });

  it("is the title of the page the dialog opened, whatever was used there before", async () => {
    const user = userEvent.setup();
    render(<Page />);

    window.history.replaceState(null, "", "/admin/movies/1");
    await user.click(screen.getByRole("button", { name: "First" }));
    window.history.replaceState(null, "", "/");
    await user.click(screen.getByRole("button", { name: "Open" }));
    await screen.findByRole("dialog");
    window.history.replaceState(null, "", "/admin/movies/1");
    await user.keyboard("{Escape}");

    await waitFor(() => expect(screen.getByRole("heading", { name: "Page" })).toHaveFocus());
  });

  it("is the page's title when nothing on the page was used yet", async () => {
    const user = userEvent.setup();
    window.history.replaceState(null, "", "/admin/untouched");
    render(<OpenedByKey />);
    await screen.findByRole("dialog");

    await user.keyboard("{Escape}");

    await waitFor(() => expect(screen.getByRole("heading", { name: "Page" })).toHaveFocus());
  });
});
