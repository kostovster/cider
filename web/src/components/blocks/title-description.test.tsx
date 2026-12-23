import { useState } from "react";
import { describe, expect, it } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Link, Route, Routes, useParams } from "react-router";

import { renderWithProviders } from "@/test/render";
import { layOutText } from "@/test/text-layout";
import { BrowserBack, Location } from "@/test/where";
import { TitleDescription } from "@/components/blocks/title-description";

const PHONE = 400;
const THREE_LINES = "a".repeat(120);
const FOUR_LINES = "a".repeat(121);

const about = () => within(screen.getByRole("region", { name: "About" }));

function Rewritten({ from, to }: { from: string; to: string }) {
  const [text, setText] = useState(from);
  return (
    <>
      <TitleDescription text={text} />
      <button type="button" onClick={() => setText((was) => (was === from ? to : from))}>
        Refresh
      </button>
    </>
  );
}

describe("TitleDescription", () => {
  it("shows a text of three lines whole, with no More", () => {
    layOutText(PHONE);
    renderWithProviders(<TitleDescription text={THREE_LINES} />);

    expect(about().getByText(THREE_LINES)).toBeInTheDocument();
    expect(about().queryByRole("button")).toBeNull();
  });

  it("opens a longer text and closes it, the focus staying on the one button", async () => {
    layOutText(PHONE);
    const user = userEvent.setup();
    renderWithProviders(<TitleDescription text={FOUR_LINES} />);

    const button = about().getByRole("button", { name: "More" });
    expect(button).toHaveAttribute("aria-expanded", "false");

    await user.tab();
    expect(button).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(button).toHaveAccessibleName("Less");
    expect(button).toHaveAttribute("aria-expanded", "true");
    expect(button).toHaveFocus();

    await user.click(button);
    expect(button).toHaveAccessibleName("More");
    expect(button).toHaveAttribute("aria-expanded", "false");
    expect(button).toHaveFocus();
  });

  it("offers More only while the width cuts the text", () => {
    const { resize } = layOutText(PHONE);
    renderWithProviders(<TitleDescription text={THREE_LINES} />);

    resize(PHONE - 10);
    expect(about().getByRole("button", { name: "More" })).toBeInTheDocument();
    resize(PHONE);
    expect(about().queryByRole("button")).toBeNull();
  });

  it("offers Less only while the opened text is longer than three lines", async () => {
    const { resize } = layOutText(PHONE);
    const user = userEvent.setup();
    renderWithProviders(<TitleDescription text={FOUR_LINES} />);

    await user.click(about().getByRole("button", { name: "More" }));
    resize(PHONE + 10);
    expect(about().queryByRole("button")).toBeNull();
    resize(PHONE);
    expect(about().getByRole("button", { name: "Less" })).toBeInTheDocument();
  });

  it("follows a text that changes", async () => {
    layOutText(PHONE);
    const user = userEvent.setup();
    renderWithProviders(<Rewritten from={FOUR_LINES} to={THREE_LINES} />);

    expect(about().getByRole("button", { name: "More" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Refresh" }));
    expect(about().getByText(THREE_LINES)).toBeInTheDocument();
    expect(about().queryByRole("button")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Refresh" }));
    expect(about().getByRole("button", { name: "More" })).toBeInTheDocument();
  });

  it("names the page its text comes from, whether cut or open", async () => {
    layOutText(PHONE);
    const user = userEvent.setup();
    const url = "https://en.wikipedia.org/wiki/The_2_Bears";
    renderWithProviders(<TitleDescription text={FOUR_LINES} source={{ name: "Wikipedia", url }} />);

    const link = about().getByRole("link", { name: "Wikipedia" });
    expect(link).toHaveAttribute("href", url);
    expect(link.parentElement).toHaveTextContent("From Wikipedia");
    await user.click(about().getByRole("button", { name: "More" }));
    expect(about().getByRole("link", { name: "Wikipedia" })).toBeInTheDocument();
  });
});

function Title() {
  const { id } = useParams();
  return (
    <>
      <h1>Title {id}</h1>
      <TitleDescription text={FOUR_LINES} />
      <Link to="/titles/2">Another title</Link>
    </>
  );
}

describe("An opened description", () => {
  function renderTitles(at: string) {
    layOutText(PHONE);
    renderWithProviders(
      <>
        <Routes>
          <Route path="/titles/:id" element={<Title />} />
        </Routes>
        <BrowserBack />
        <Location />
      </>,
      [at],
    );
  }

  it("is open when its page is gone back to, and closed on another title", async () => {
    const user = userEvent.setup();
    renderTitles("/titles/1?open=Single");

    await user.click(about().getByRole("button", { name: "More" }));
    expect(screen.getByTestId("location")).toHaveTextContent("/titles/1?open=Single%2Cabout");

    await user.click(screen.getByRole("link", { name: "Another title" }));
    expect(screen.getByRole("heading", { name: "Title 2" })).toBeInTheDocument();
    expect(about().getByRole("button", { name: "More" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Browser back" }));
    expect(await screen.findByRole("heading", { name: "Title 1" })).toBeInTheDocument();
    await user.click(about().getByRole("button", { name: "Less" }));
    expect(screen.getByTestId("location")).toHaveTextContent(/^\/titles\/1\?open=Single$/);
  });
});
