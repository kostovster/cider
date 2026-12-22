import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Route, Routes, useNavigate, useSearchParams } from "react-router";

import { renderWithProviders } from "@/test/render";

function List() {
  const setParams = useSearchParams()[1];
  return (
    <>
      <Link to="/title">A title</Link>
      <button type="button" onClick={() => setParams({ lens: "missing" }, { replace: true })}>
        Missing
      </button>
    </>
  );
}

function Title() {
  const navigate = useNavigate();
  return (
    <button type="button" onClick={() => void navigate(-1)}>
      Browser back
    </button>
  );
}

function renderPages(entry: string) {
  renderWithProviders(
    <Routes>
      <Route path="/list" element={<List />} />
      <Route path="/title" element={<Title />} />
    </Routes>,
    [entry],
  );
  return userEvent.setup();
}

function readerScrollsTo(y: number): void {
  act(() => {
    vi.stubGlobal("scrollY", y);
    window.dispatchEvent(new Event("scroll"));
  });
}

describe("TrailProvider", () => {
  const scrollTo = vi.fn();

  beforeEach(() => {
    scrollTo.mockReset();
    vi.stubGlobal("scrollTo", scrollTo);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("starts an opened page at its top, not the loaded one nor one whose lens changed", async () => {
    const user = renderPages("/list");
    await user.click(screen.getByRole("button", { name: "Missing" }));
    expect(scrollTo).not.toHaveBeenCalled();

    await user.click(screen.getByRole("link", { name: "A title" }));
    expect(scrollTo.mock.calls).toEqual([[0, 0]]);
  });

  it("leaves the place of a page gone back to with the browser", async () => {
    const user = renderPages("/list");
    readerScrollsTo(3617);
    await user.click(screen.getByRole("link", { name: "A title" }));
    scrollTo.mockClear();

    await user.click(screen.getByRole("button", { name: "Browser back" }));
    expect(screen.getByRole("link", { name: "A title" })).toBeInTheDocument();
    expect(window.history.scrollRestoration).toBe("auto");
    expect(scrollTo).not.toHaveBeenCalled();
  });

  it("puts back a page whose address names an anchor, which the browser would go to", async () => {
    const user = renderPages("/list#history");
    expect(window.history.scrollRestoration).toBe("manual");
    readerScrollsTo(2353);
    await user.click(screen.getByRole("link", { name: "A title" }));
    readerScrollsTo(0);
    scrollTo.mockClear();

    await user.click(screen.getByRole("button", { name: "Browser back" }));
    expect(scrollTo.mock.calls).toEqual([[0, 2353]]);
  });
});
