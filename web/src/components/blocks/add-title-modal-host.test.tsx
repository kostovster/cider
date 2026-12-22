import { afterEach, describe, expect, it } from "vitest";
import { act, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { SEVERANCE, stubLists } from "@/test/add-title";
import { renderWithProviders } from "@/test/render";
import { Location } from "@/test/where";
import { AddTitleModalHost } from "@/components/blocks/add-title-modal-host";
import { useUiStore } from "@/store";

function renderHost(at: string) {
  return renderWithProviders(
    <>
      <AddTitleModalHost />
      <Location />
    </>,
    [at],
  );
}

afterEach(() => useUiStore.getState().closeAddModal());

describe("AddTitleModalHost", () => {
  it("shows nothing until the store asks for the dialog, whatever the address says", () => {
    renderHost("/admin/movies?add=movie");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("opens the search the store asks for", async () => {
    renderHost("/admin/series");

    act(() => useUiStore.getState().openAddModal("series"));

    expect(await screen.findByRole("dialog", { name: "Add series" })).toBeInTheDocument();
  });

  it("opens on what the palette's pick has to be asked", async () => {
    stubLists();
    renderHost("/admin/movies");

    act(() => useUiStore.getState().openAddPick({ kind: "series", candidate: SEVERANCE }));

    expect(await screen.findByRole("dialog", { name: "Severance" })).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: "Add series" })).toBeInTheDocument();
    expect(screen.getByText("Series · 2022 · TMDB")).toBeInTheDocument();
    expect(screen.queryByRole("searchbox")).toBeNull();
  });

  it("keeps the list's own search when it closes", async () => {
    const user = userEvent.setup();
    renderHost("/admin/movies?q=gladiator&lens=missing");
    act(() => useUiStore.getState().openAddModal("movie"));
    await screen.findByRole("dialog");

    await user.keyboard("{Escape}");

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByTestId("location")).toHaveTextContent(
      "/admin/movies?q=gladiator&lens=missing",
    );
  });
});
