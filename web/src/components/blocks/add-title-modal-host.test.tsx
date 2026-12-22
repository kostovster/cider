import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, screen } from "@testing-library/react";
import { http, HttpResponse } from "msw";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { METADATA_PROFILE, QUALITY_PROFILE, ROOT_FOLDER } from "@/test/fixtures";
import { AddTitleModalHost } from "@/components/blocks/add-title-modal-host";
import { useUiStore } from "@/store";

function stubConfig() {
  server.use(
    http.get("/api/root-folders", () => HttpResponse.json([ROOT_FOLDER])),
    http.get("/api/quality-profiles", () => HttpResponse.json([QUALITY_PROFILE])),
    http.get("/api/metadata-profiles", () => HttpResponse.json([METADATA_PROFILE])),
  );
}

function renderHost(initialEntries: string[]) {
  return renderWithProviders(<AddTitleModalHost />, initialEntries);
}

beforeEach(() => {
  useUiStore.getState().closeAddModal();
});
afterEach(() => {
  useUiStore.getState().closeAddModal();
});

describe("AddTitleModalHost", () => {
  it("renders nothing when neither the store nor the URL requests the modal", () => {
    stubConfig();
    renderHost(["/admin/movies"]);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("opens the modal prefilled from an ?add=movie&q= deep-link", async () => {
    stubConfig();
    let lookupUrl = "";
    server.use(
      http.get("/api/movies/lookup", ({ request }) => {
        lookupUrl = request.url;
        return HttpResponse.json([
          {
            title: "Dune: Part Two",
            tmdb_id: 693134,
            year: 2024,
            poster_url: "https://img.example/dune2.jpg",
            overview: "",
          },
        ]);
      }),
    );

    renderHost(["/admin/movies?add=movie&q=dune"]);

    expect(await screen.findByRole("button", { name: /Dune: Part Two/ })).toBeInTheDocument();
    expect(new URL(lookupUrl).searchParams.get("query")).toBe("dune");
    expect(screen.getByLabelText("TMDB search")).toHaveValue("dune");
  });

  it("opens the series modal when the store action is dispatched", async () => {
    stubConfig();
    renderHost(["/admin/series"]);

    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    useUiStore.getState().openAddModal("series", "");

    expect(await screen.findByLabelText("TMDB search")).toBeInTheDocument();
    expect(screen.getByText("Add series")).toBeInTheDocument();
  });

  it("opens the artist modal from an ?add=artist deep-link", async () => {
    stubConfig();
    renderHost(["/admin/artists?add=artist"]);

    expect(await screen.findByLabelText("MusicBrainz search")).toBeInTheDocument();
    expect(screen.getByText("Add artist")).toBeInTheDocument();
  });

  it("opens the Add dialog on a candidate the palette picked", async () => {
    stubConfig();
    renderHost(["/admin/movies"]);

    act(() => {
      useUiStore.getState().openAddPick({
        kind: "series",
        candidate: { title: "Odyssey 5", tmdb_id: 4_589, year: 2002, library: null },
      });
    });

    expect(await screen.findByRole("dialog", { name: "Odyssey 5" })).toBeInTheDocument();
    expect(await screen.findByText("Series · 2002 · TMDB")).toBeInTheDocument();
    expect(screen.queryByLabelText("TMDB search")).not.toBeInTheDocument();
  });

  it("ignores an unknown ?add= kind", () => {
    stubConfig();
    renderHost(["/admin/movies?add=bogus"]);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});
