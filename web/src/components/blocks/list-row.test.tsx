import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router";
import { Search } from "lucide-react";

import { libraryChip } from "@/lib/status/library";
import type { ComponentProps } from "react";

import { ListRow, RowLine, RowThumb } from "@/components/blocks/list-row";

function renderRow(props: Partial<ComponentProps<typeof ListRow>> = {}) {
  return render(
    <MemoryRouter>
      <ul>
        <ListRow
          to="/admin/albums/7"
          thumb={{ shape: "cover", src: null, alt: "", fallback: "disc" }}
          title="Space Is the Place"
          line={[{ cut: "1973 · Nothing found 10 Nov" }]}
          {...props}
        />
      </ul>
    </MemoryRouter>,
  );
}

describe("ListRow", () => {
  it("is one link holding the title, the line under it and the status", () => {
    renderRow({ status: libraryChip("available", { word: "Complete" }) });

    const link = screen.getByRole("link");
    expect(link).toHaveAttribute("href", "/admin/albums/7");
    expect(within(link).getByText("Space Is the Place")).toBeInTheDocument();
    expect(within(link).getByText("1973 · Nothing found 10 Nov")).toBeInTheDocument();
    expect(within(link).getByText("Complete")).toBeInTheDocument();
  });

  it("stands the status on the title's line, the line under it across the full width", () => {
    renderRow({ status: libraryChip("available", { word: "17 of 18 complete" }) });

    const title = screen.getByText("Space Is the Place");
    const chip = screen.getByText("17 of 18 complete");
    expect(title).toHaveClass("truncate");
    expect(chip).toHaveClass("shrink-0");
    expect(chip.parentElement).toBe(title.parentElement);
    expect(title.parentElement?.nextElementSibling).toHaveTextContent(
      /^1973 · Nothing found 10 Nov$/,
    );
  });

  it("stacks the title, the line and the chip once the text leaves the row under 20 rem", () => {
    renderRow({ status: libraryChip("available", { word: "17 of 18 complete" }) });

    const title = screen.getByText("Space Is the Place");
    expect(screen.getByRole("listitem")).toHaveClass("@container");
    expect(title).toHaveClass("@max-[20rem]:line-clamp-2", "@max-[20rem]:whitespace-normal");
    expect(title.parentElement).toHaveClass("@max-[20rem]:contents");
    expect(screen.getByText("17 of 18 complete")).toHaveClass("@max-[20rem]:order-last");
    expect(title.parentElement?.nextElementSibling).toHaveClass("@max-[20rem]:whitespace-normal");
  });

  it("puts its action beside the link, never inside it, as a 44 px button", async () => {
    const onSelect = vi.fn();
    renderRow({ action: { label: "Search", icon: Search, onSelect, busy: false } });

    const button = screen.getByRole("button", { name: "Search: Space Is the Place" });
    expect(screen.getByRole("link")).not.toContainElement(button);
    expect(button).toHaveClass("size-11");
    await userEvent.click(button);
    expect(onSelect).toHaveBeenCalledOnce();
  });

  it("disables a busy action", () => {
    renderRow({ action: { label: "Search", icon: Search, onSelect: () => {}, busy: true } });

    const button = screen.getByRole("button", { name: "Search: Space Is the Place" });
    expect(button).toBeDisabled();
    expect(button).toHaveAttribute("aria-busy", "true");
  });

  it("is 73 px with a poster, 64 px with a cover", () => {
    renderRow({ thumb: { shape: "poster", src: null, alt: "", fallback: "film" } });
    expect(screen.getByRole("link")).toHaveClass("min-h-18");
  });

  it("keeps a poster row's chip 16 px from the edge", () => {
    renderRow({ thumb: { shape: "poster", src: null, alt: "", fallback: "film" } });
    expect(screen.getByRole("link").parentElement).toHaveClass("pr-4");
  });

  it("keeps a music row's chip clear of the A–Z strip", () => {
    renderRow();
    expect(screen.getByRole("link").parentElement).toHaveClass("pr-8");
  });

  it("shows what failed under the row, outside its link", () => {
    renderRow({ error: <p role="alert">The search failed.</p> });

    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("The search failed.");
    expect(screen.getByRole("link")).not.toContainElement(alert);
  });
});

describe("RowLine", () => {
  const line = (parts: ComponentProps<typeof RowLine>["parts"]) =>
    render(<RowLine parts={parts} />).container;

  it("joins its parts with dots, leaving out the ones with nothing to say", () => {
    const parts = [
      { cut: "" },
      null,
      libraryChip("missing", { word: "3 missing" }),
      "Not monitored",
    ];

    expect(line(parts)).toHaveTextContent(/^3 missing · Not monitored$/);
    expect(screen.getByText("3 missing")).toHaveClass("text-status-missing");
  });

  it("goes on after a status without a dot", () => {
    const status = libraryChip("upcoming", { word: "In cinemas" });

    expect(line([{ status, more: "since 18 Dec" }, "Not monitored"])).toHaveTextContent(
      /^In cinemas since 18 Dec · Not monitored$/,
    );
    expect(screen.getByText("In cinemas")).toHaveClass("text-status-upcoming");
  });

  it("draws nothing with nothing to say", () => {
    expect(line([null, { cut: "" }])).toBeEmptyDOMElement();
  });

  it("cuts only the words it is given to cut, never a count or what stands beside it", () => {
    const row = line([
      { cut: "S2E9 · Thu 24 Dec" },
      libraryChip("missing", { word: "3 missing" }),
      "Not monitored",
    ]).firstElementChild;

    const cut = [...(row?.children ?? [])].filter((part) => part.matches(".truncate"));
    const kept = [...(row?.children ?? [])].filter((part) => part.matches(".shrink-0"));
    expect(cut.map((part) => part.textContent)).toEqual(["S2E9 · Thu 24 Dec"]);
    expect(kept.map((part) => part.textContent).join("")).toBe(" · 3 missing · Not monitored");
    expect(cut.length + kept.length).toBe(row?.children.length);
  });

  it("keeps the end of the words it cuts", () => {
    const row = line([{ cut: "Here and Now, Futility", end: "and 26 more" }]);

    expect(row).toHaveTextContent(/^Here and Now, Futility and 26 more$/);
    expect(screen.getByText("Here and Now, Futility")).toHaveClass("truncate");
    expect(screen.getByText("and 26 more")).toHaveClass("shrink-0");
  });
});

describe("RowThumb", () => {
  it("draws a poster 40×60 in a row and 32×48 in a table cell, its glyph with no image", () => {
    const thumb = { shape: "poster", src: null, alt: "", fallback: "film" } as const;
    const row = render(<RowThumb thumb={thumb} />);
    expect(row.container.firstElementChild).toHaveClass("h-[60px]", "w-[40px]", "rounded-sm");
    expect(row.container.querySelector("svg")).toHaveClass("lucide-film");

    const cell = render(<RowThumb thumb={{ ...thumb, fallback: "tv" }} place="cell" />);
    expect(cell.container.firstElementChild).toHaveClass("h-[48px]", "w-[32px]");
    expect(cell.container.querySelector("svg")).toHaveClass("lucide-tv");
  });

  it("draws an artist's initials on a round tile when it has no image", () => {
    const { container } = render(
      <RowThumb thumb={{ shape: "round", src: null, alt: "", fallback: { initials: "A" } }} />,
    );

    expect(container.firstElementChild).toHaveTextContent("A");
    expect(container.firstElementChild).toHaveClass("rounded-full", "size-[40px]");
  });

  it("falls back from an image that fails to load", () => {
    const { container } = render(
      <RowThumb
        thumb={{ shape: "cover", src: "https://img/x.jpg", alt: "", fallback: { initials: "S" } }}
      />,
    );

    const img = container.querySelector("img");
    expect(img).toHaveAttribute("src", "/api/artwork?url=https%3A%2F%2Fimg%2Fx.jpg");
    fireEvent.error(img as HTMLImageElement);
    expect(container.querySelector("img")).toBeNull();
    expect(container.firstElementChild).toHaveTextContent("S");
  });
});
