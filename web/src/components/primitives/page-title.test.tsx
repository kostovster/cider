import { afterEach, describe, expect, it } from "vitest";
import { act, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Route, Routes, useNavigate } from "react-router";

import { PageTitle } from "@/components/primitives/page-title";
import { renderWithProviders } from "@/test/render";

function GoBack() {
  const navigate = useNavigate();
  return (
    <button type="button" onClick={() => void navigate(-1)}>
      Browser back
    </button>
  );
}

function renderPages(entry = "/list") {
  renderWithProviders(
    <>
      <nav>
        <Link to="/list">List tab</Link>
      </nav>
      <input aria-label="Field" />
      <GoBack />
      <main tabIndex={-1}>
        <Routes>
          <Route
            path="/list"
            element={
              <>
                <PageTitle>Movies</PageTitle>
                <Link to="/title/1">First film</Link>
                <Link to="/title/2?from=list">Second film</Link>
                <Link to="/title/2?from=list#files">Its files</Link>
              </>
            }
          />
          <Route
            path="/title/:id"
            element={<PageTitle tab="Clayface (2026)">Clayface</PageTitle>}
          />
        </Routes>
      </main>
    </>,
    [entry],
  );
  return userEvent.setup();
}

function heading(): HTMLElement {
  return screen.getByRole("heading", { level: 1 });
}

describe("PageTitle", () => {
  afterEach(() => {
    document.title = "";
  });

  it("names the browser tab after the page", async () => {
    const user = renderPages();
    expect(document.title).toBe("Movies · cider");

    await user.click(screen.getByRole("link", { name: "First film" }));
    expect(heading()).toHaveTextContent("Clayface");
    expect(document.title).toBe("Clayface (2026) · cider");
  });

  it("takes no focus on the first load", () => {
    renderPages();
    expect(document.body).toHaveFocus();
  });

  it("takes the focus of an opened page, a link of the navigation included", async () => {
    const user = renderPages();
    await user.click(screen.getByRole("link", { name: "First film" }));
    expect(heading()).toHaveFocus();

    await user.click(screen.getByRole("link", { name: "List tab" }));
    expect(heading()).toHaveTextContent("Movies");
    expect(heading()).toHaveFocus();
  });

  it("takes the focus <main> took from a tap that no control held", async () => {
    const user = renderPages();
    const row = screen.getByRole("link", { name: "First film" });
    act(() => screen.getByRole("main").focus());
    row.addEventListener("mousedown", (event) => event.preventDefault());
    await user.click(row);
    expect(heading()).toHaveFocus();
  });

  it("leaves the focus with a field that holds it", async () => {
    const user = renderPages();
    const row = screen.getByRole("link", { name: "First film" });
    row.addEventListener("mousedown", (event) => event.preventDefault());
    await user.click(screen.getByRole("textbox", { name: "Field" }));
    await user.click(row);
    expect(heading()).toHaveTextContent("Clayface");
    expect(screen.getByRole("textbox", { name: "Field" })).toHaveFocus();
  });

  it("focuses the row a page was left by when it is gone back to", async () => {
    const user = renderPages();
    await user.click(screen.getByRole("link", { name: "Second film" }));
    const back = screen.getByRole("button", { name: "Browser back" });
    back.addEventListener("mousedown", (event) => event.preventDefault());
    act(() => heading().blur());
    await user.click(back);
    expect(screen.getByRole("link", { name: "Second film" })).toHaveFocus();
  });

  it("tells the link a page was left by from another to the same page", async () => {
    const user = renderPages();
    await user.click(screen.getByRole("link", { name: "Its files" }));
    const back = screen.getByRole("button", { name: "Browser back" });
    back.addEventListener("mousedown", (event) => event.preventDefault());
    act(() => heading().blur());
    await user.click(back);
    expect(screen.getByRole("link", { name: "Its files" })).toHaveFocus();
  });
});
