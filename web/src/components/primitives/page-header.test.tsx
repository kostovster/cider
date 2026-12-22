import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { MemoryRouter } from "react-router";

import { PageHeader } from "@/components/primitives/page-header";
import { PhoneSearchContext } from "@/components/primitives/phone-search-context";

describe("PageHeader", () => {
  it("renders the title as the page's one level-1 heading", () => {
    render(<PageHeader title="Movies" />);
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Movies");
  });

  it("names the browser tab after the title, or after its own name for it", () => {
    const { rerender } = render(<PageHeader title="Movies" />);
    expect(document.title).toBe("Movies · cider");
    rerender(<PageHeader title="Welcome to cider" tab="Setup" />);
    expect(document.title).toBe("Setup · cider");
  });

  it("renders the description muted at the 16/24 body size", () => {
    render(<PageHeader title="Movies" description="12 monitored movies have no file" />);
    const desc = screen.getByText("12 monitored movies have no file");
    expect(desc).toHaveClass("text-muted-foreground", "text-body-m");
  });

  it("links back to the page it was pushed from, above the title", () => {
    render(
      <MemoryRouter>
        <PageHeader title="Downloads" back={{ label: "Home", to: "/admin" }} />
      </MemoryRouter>,
    );
    const back = screen.getByRole("link", { name: "Home" });
    expect(back).toHaveAttribute("href", "/admin");
    expect(back.compareDocumentPosition(screen.getByRole("heading", { level: 1 }))).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING,
    );
  });

  it("omits description and actions when not provided", () => {
    render(<PageHeader title="Movies" />);
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
    expect(screen.getByRole("banner").textContent).toBe("Movies");
  });

  it("shows the actions on every viewport when the screen passes no phone actions", () => {
    render(<PageHeader title="Movies" actions={<button type="button">Add</button>} />);
    const add = screen.getByRole("button", { name: "Add" });
    expect(add.parentElement).not.toHaveClass("max-lg:hidden");
  });

  it("puts the phone actions in the title row and keeps the actions for desktop", () => {
    render(
      <PageHeader
        title="Home"
        actions={<button type="button">Add</button>}
        phoneActions={<button type="button">Account</button>}
      />,
    );
    const heading = screen.getByRole("heading", { level: 1 });
    const account = screen.getByRole("button", { name: "Account" });
    expect(account.parentElement?.parentElement).toBe(heading.parentElement);
    expect(account.parentElement).toHaveClass("lg:hidden");
    expect(screen.getByRole("button", { name: "Add" }).parentElement).toHaveClass("max-lg:hidden");
  });

  it("puts the search button first in the phone title row where search is offered", async () => {
    const user = userEvent.setup();
    const openSearch = vi.fn();
    render(
      <PhoneSearchContext.Provider value={openSearch}>
        <PageHeader
          title="Home"
          actions={<button type="button">Add</button>}
          phoneActions={<button type="button">Account</button>}
        />
      </PhoneSearchContext.Provider>,
    );
    const row = screen.getByRole("heading", { level: 1 }).parentElement;
    const search = screen.getByRole("button", { name: "Open search" });
    expect(search.parentElement?.parentElement).toBe(row);
    expect(search.parentElement).toHaveClass("lg:hidden");
    expect(search.nextElementSibling).toBe(screen.getByRole("button", { name: "Account" }));
    expect(screen.getByRole("button", { name: "Add" }).parentElement).toHaveClass("max-lg:hidden");

    await user.click(search);
    expect(openSearch).toHaveBeenCalledOnce();
  });

  it("draws no search button on a pushed page, where search is offered", () => {
    render(
      <MemoryRouter>
        <PhoneSearchContext.Provider value={vi.fn()}>
          <PageHeader
            title="Downloads"
            back={{ label: "Home", to: "/admin" }}
            phoneActions={<button type="button">Clear</button>}
          />
        </PhoneSearchContext.Provider>
      </MemoryRouter>,
    );
    expect(screen.getByRole("button", { name: "Clear" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open search" })).not.toBeInTheDocument();
  });

  it("keeps the actions on every viewport beside the search when the screen passes no phone actions", () => {
    render(
      <PhoneSearchContext.Provider value={vi.fn()}>
        <PageHeader title="Movies" actions={<button type="button">Add</button>} />
      </PhoneSearchContext.Provider>,
    );
    expect(screen.getByRole("button", { name: "Open search" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add" }).parentElement).not.toHaveClass(
      "max-lg:hidden",
    );
  });
});
