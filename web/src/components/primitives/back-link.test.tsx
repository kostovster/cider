import { describe, expect, it } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Route, Routes, useSearchParams } from "react-router";

import { BackLink } from "@/components/primitives/back-link";
import { renderWithProviders } from "@/test/render";
import { Location } from "@/test/where";

const LIST = "/movies?lens=missing&q=star";

function Title() {
  const setParams = useSearchParams()[1];
  return (
    <>
      <BackLink label="Movies" to="/movies" />
      <button type="button" onClick={() => setParams({ open: "files" }, { replace: true })}>
        Open files
      </button>
    </>
  );
}

function renderAt(entry: string) {
  renderWithProviders(
    <>
      <Routes>
        <Route path="/movies" element={<Link to="/movies/7">A film</Link>} />
        <Route path="/movies/7" element={<Title />} />
        <Route path="/" element={<Link to="/movies/7">A film on Home</Link>} />
      </Routes>
      <Location />
    </>,
    [entry],
  );
  return userEvent.setup();
}

function address(): string | null {
  return screen.getByTestId("location").textContent;
}

describe("BackLink", () => {
  it("returns to the list with its lens and search", async () => {
    const user = renderAt(LIST);
    await user.click(screen.getByRole("link", { name: "A film" }));

    const back = screen.getByRole("link", { name: "Movies" });
    expect(back).toHaveAttribute("href", "/movies");
    await user.click(back);

    expect(address()).toBe(LIST);
  });

  it("goes back to the list after the page rewrote its own address", async () => {
    const user = renderAt(LIST);
    await user.click(screen.getByRole("link", { name: "A film" }));
    await user.click(screen.getByRole("button", { name: "Open files" }));
    expect(address()).toBe("/movies/7?open=files");

    await user.click(screen.getByRole("link", { name: "Movies" }));

    expect(address()).toBe(LIST);
  });

  it("opens the list when the page was opened from elsewhere", async () => {
    const user = renderAt("/");
    await user.click(screen.getByRole("link", { name: "A film on Home" }));
    await user.click(screen.getByRole("link", { name: "Movies" }));

    expect(address()).toBe("/movies");
  });

  it("opens the list when nothing came before the page", async () => {
    const user = renderAt("/movies/7");
    await user.click(screen.getByRole("link", { name: "Movies" }));

    expect(address()).toBe("/movies");
  });

  it.each(["Meta", "Control", "Shift"])("leaves a click with %s to the browser", async (key) => {
    const user = renderAt(LIST);
    await user.click(screen.getByRole("link", { name: "A film" }));
    const back = screen.getByRole("link", { name: "Movies" });
    let prevented = true;
    window.addEventListener(
      "click",
      (event) => {
        prevented = event.defaultPrevented;
        event.preventDefault();
      },
      { once: true },
    );

    await user.keyboard(`{${key}>}`);
    await user.click(back);
    await user.keyboard(`{/${key}}`);

    expect(prevented).toBe(false);
    expect(address()).toBe("/movies/7");
  });
});
