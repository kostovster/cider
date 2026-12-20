import { describe, it } from "vitest";
import { render, screen } from "@testing-library/react";

import { Badge } from "@/components/ui/badge";
import { Command, CommandItem, CommandList } from "@/components/ui/command";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Table, TableBody, TableCell, TableRow } from "@/components/ui/table";
import {
  classesOf,
  EXPANDED_ROW,
  expectCaption,
  expectText,
  FOCUS,
  HIGHLIGHTED,
  HOVER,
  SELECTED_ROW,
} from "@/test/contrast";

function Captions() {
  return (
    <>
      Title <span className="text-muted-foreground">2001</span>
    </>
  );
}

describe("ui palette A contrast", () => {
  it("keeps a command row's captions at AA when hovered or highlighted", () => {
    render(
      <Command>
        <CommandList>
          <CommandItem>
            <Captions />
          </CommandItem>
        </CommandList>
      </Command>,
    );
    const row = classesOf(screen.getByRole("option"));
    for (const variants of [HOVER, HIGHLIGHTED]) {
      expectCaption("command row", row, "text-muted-foreground", ["--popover"], variants);
    }
  });

  it("keeps a menu item's captions at AA when highlighted", () => {
    render(
      <DropdownMenu open>
        <DropdownMenuTrigger>Albums</DropdownMenuTrigger>
        <DropdownMenuContent>
          <DropdownMenuItem>
            <Captions />
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>,
    );
    const item = screen.getByRole("menuitem");
    const menu = classesOf(item.closest("[role=menu]"));
    expectCaption(
      "menu item",
      classesOf(item),
      "text-muted-foreground",
      [menu, "--background"],
      FOCUS,
    );
  });

  it("keeps a table row's captions at AA when hovered, expanded or selected", () => {
    render(
      <Table>
        <TableBody>
          <TableRow data-state="selected">
            <TableCell>
              <Captions />
            </TableCell>
          </TableRow>
        </TableBody>
      </Table>,
    );
    const row = classesOf(screen.getByRole("row"));
    for (const variants of [HOVER, EXPANDED_ROW, SELECTED_ROW]) {
      expectCaption("table row", row, "text-muted-foreground", ["--card"], variants);
    }
  });

  it("keeps the destructive badge's label at AA at rest and, as a link, hovered", () => {
    render(
      <Badge variant="destructive" asChild>
        <a href="/request/mine">Declined</a>
      </Badge>,
    );
    const badge = classesOf(screen.getByRole("link", { name: "Declined" }));
    expectText("destructive badge", badge, ["--card"]);
    expectText("destructive badge, hovered", badge, ["--card"], {
      variants: ["", "[a&]:hover:"],
    });
  });
});
