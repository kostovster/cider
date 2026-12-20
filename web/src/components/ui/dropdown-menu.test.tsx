import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "./dropdown-menu";

function renderOpenMenu() {
  render(
    <DropdownMenu open>
      <DropdownMenuTrigger>Add client</DropdownMenuTrigger>
      <DropdownMenuContent aria-label="Add client">
        <DropdownMenuItem>SABnzbd</DropdownMenuItem>
        <DropdownMenuItem disabled>qBittorrent</DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>,
  );
  return screen.getByRole("menu");
}

describe("DropdownMenu as the drawn .menu", () => {
  it("draws the panel on --card with an --input border, a 12px radius, 4px padding and no shadow", () => {
    const menu = renderOpenMenu();
    expect(menu).toHaveClass("bg-card", "border-input", "rounded-lg", "p-1");
    expect(menu.className).not.toMatch(/(^|\s)shadow-/);
  });

  it("draws each item 36px tall with 12px sides, an 8px radius and 14/20 text at weight 500", () => {
    renderOpenMenu();
    const item = screen.getByRole("menuitem", { name: "SABnzbd" });
    expect(item).toHaveClass("px-3", "py-2", "rounded-md", "text-body", "font-medium");
  });

  it("draws a disabled item in --muted-foreground, not dimmed", () => {
    renderOpenMenu();
    const item = screen.getByRole("menuitem", { name: "qBittorrent" });
    expect(item).toHaveClass("data-[disabled]:text-muted-foreground");
    expect(item).not.toHaveClass("data-[disabled]:opacity-50");
  });
});
