import { createRef } from "react";
import { describe, expect, it, vi } from "vitest";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Pencil, Trash2 } from "lucide-react";

import { ResourceRowMenu, type ResourceRowAction } from "@/components/blocks/resource-row";

function action(id: string, extra: Partial<ResourceRowAction> = {}): ResourceRowAction {
  return { id, label: id, onSelect: vi.fn(), ...extra };
}

async function openMenu(actions: ResourceRowAction[]) {
  const user = userEvent.setup();
  render(<ResourceRowMenu actions={actions} menuLabel="Actions for qBit" />);
  await user.click(screen.getByRole("button", { name: "Actions for qBit" }));
  return { user, menu: await screen.findByRole("menu") };
}

describe("ResourceRowMenu", () => {
  it("puts destructive actions last, after a separator, danger-styled", async () => {
    const { menu } = await openMenu([
      action("Delete", { icon: Trash2, destructive: true }),
      action("Edit", { icon: Pencil }),
      action("Test"),
    ]);

    const items = within(menu).getAllByRole("menuitem");
    expect(items.map((item) => item.textContent)).toEqual(["Edit", "Test", "Delete"]);
    expect(items[2]).toHaveAttribute("data-variant", "destructive");
    expect(items[0]).toHaveAttribute("data-variant", "default");
    expect(within(menu).getByRole("separator")).toBeInTheDocument();
  });

  it("omits the separator when there is no destructive action", async () => {
    const { menu } = await openMenu([action("Edit")]);

    expect(within(menu).queryByRole("separator")).not.toBeInTheDocument();
  });

  it("omits the separator when every action is destructive", async () => {
    const { menu } = await openMenu([action("Revoke", { destructive: true })]);

    expect(within(menu).getByRole("menuitem", { name: "Revoke" })).toBeInTheDocument();
    expect(within(menu).queryByRole("separator")).not.toBeInTheDocument();
  });

  it("runs the selected action and skips a disabled one", async () => {
    const edit = action("Edit");
    const test = action("Test", { disabled: true });
    const { user } = await openMenu([edit, test]);

    const disabledItem = screen.getByRole("menuitem", { name: "Test" });
    expect(disabledItem).toHaveAttribute("aria-disabled", "true");
    await user.click(disabledItem);
    expect(test.onSelect).not.toHaveBeenCalled();

    await user.click(screen.getByRole("menuitem", { name: "Edit" }));
    expect(edit.onSelect).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });

  it("hands its trigger to menuTriggerRef, which takes focus back when the menu closes", async () => {
    const user = userEvent.setup();
    const triggerRef = createRef<HTMLButtonElement>();
    render(
      <ResourceRowMenu
        actions={[action("Edit")]}
        menuLabel="Actions for NZBgeek"
        menuTriggerRef={triggerRef}
      />,
    );

    const trigger = screen.getByRole("button", { name: "Actions for NZBgeek" });
    expect(triggerRef.current).toBe(trigger);

    await user.click(trigger);
    await screen.findByRole("menu");
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });
});
