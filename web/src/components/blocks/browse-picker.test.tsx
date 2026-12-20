import { describe, expect, it, vi } from "vitest";
import { http, HttpResponse } from "msw";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";

import { BrowsePicker } from "@/components/blocks/browse-picker";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { AT_REST_AND_HOVERED, classesOf, expectText, surfaceOf } from "@/test/contrast";

describe("BrowsePicker", () => {
  it("lists folders and selects the current path", async () => {
    server.use(
      http.get("*/api/fs/browse", ({ request }) => {
        const path = new URL(request.url).searchParams.get("path");
        if (path === "/data") {
          return HttpResponse.json([
            { name: "movies", path: "/data/movies" },
            { name: "tv", path: "/data/tv" },
          ]);
        }
        return HttpResponse.json([{ name: "data", path: "/data" }]);
      }),
    );

    const onSelect = vi.fn();
    renderWithProviders(
      <BrowsePicker open onOpenChange={() => {}} startPath="/data" onSelect={onSelect} />,
    );

    expect(await screen.findByText("movies")).toBeInTheDocument();
    expect(screen.getByText("tv")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Use this folder" }));
    expect(onSelect).toHaveBeenCalledWith("/data");
  });

  it("descends into a subfolder on double-click", async () => {
    server.use(
      http.get("*/api/fs/browse", ({ request }) => {
        const path = new URL(request.url).searchParams.get("path");
        if (path === "/data/movies") {
          return HttpResponse.json([{ name: "4k", path: "/data/movies/4k" }]);
        }
        return HttpResponse.json([{ name: "movies", path: "/data/movies" }]);
      }),
    );

    renderWithProviders(
      <BrowsePicker open onOpenChange={() => {}} startPath="/data" onSelect={() => {}} />,
    );

    await userEvent.dblClick(await screen.findByText("movies"));
    expect(await screen.findByText("4k")).toBeInTheDocument();
  });

  it("highlights the clicked row and commits its path", async () => {
    server.use(
      http.get("*/api/fs/browse", () =>
        HttpResponse.json([
          { name: "movies", path: "/data/movies" },
          { name: "tv", path: "/data/tv" },
        ]),
      ),
    );

    const onSelect = vi.fn();
    renderWithProviders(
      <BrowsePicker open onOpenChange={() => {}} startPath="/data" onSelect={onSelect} />,
    );

    const moviesRow = (await screen.findByText("movies")).closest("button");
    if (!(moviesRow instanceof HTMLButtonElement)) {
      throw new Error("expected a folder row button");
    }
    expect(moviesRow).toHaveAttribute("aria-selected", "false");

    await userEvent.click(moviesRow);
    expect(moviesRow).toHaveAttribute("aria-selected", "true");
    expect(moviesRow.className).toContain("bg-link/15");
    expect(moviesRow).toHaveTextContent("▸");

    await userEvent.click(screen.getByRole("button", { name: "Use this folder" }));
    expect(onSelect).toHaveBeenCalledWith("/data/movies");
  });

  it("descends with ArrowRight and ascends with ArrowLeft", async () => {
    server.use(
      http.get("*/api/fs/browse", ({ request }) => {
        const path = new URL(request.url).searchParams.get("path");
        if (path === "/data/movies") {
          return HttpResponse.json([{ name: "4k", path: "/data/movies/4k" }]);
        }
        return HttpResponse.json([{ name: "movies", path: "/data/movies" }]);
      }),
    );

    renderWithProviders(
      <BrowsePicker open onOpenChange={() => {}} startPath="/data" onSelect={() => {}} />,
    );

    const moviesRow = (await screen.findByText("movies")).closest("button");
    if (!(moviesRow instanceof HTMLButtonElement)) {
      throw new Error("expected a folder row button");
    }
    moviesRow.focus();
    await userEvent.keyboard("{ArrowRight}");
    expect(await screen.findByText("4k")).toBeInTheDocument();

    const childRow = (await screen.findByText("4k")).closest("button");
    if (!(childRow instanceof HTMLButtonElement)) {
      throw new Error("expected a folder row button");
    }
    childRow.focus();
    await userEvent.keyboard("{ArrowLeft}");
    expect(await screen.findByText("movies")).toBeInTheDocument();
  });

  it("exposes the folder rows as a listbox of options", async () => {
    server.use(
      http.get("*/api/fs/browse", () =>
        HttpResponse.json([
          { name: "movies", path: "/data/movies" },
          { name: "tv", path: "/data/tv" },
        ]),
      ),
    );

    renderWithProviders(
      <BrowsePicker open onOpenChange={() => {}} startPath="/data" onSelect={() => {}} />,
    );

    const listbox = await screen.findByRole("listbox", { name: "Folders" });
    expect(listbox).toBeInTheDocument();
    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(2);
    expect(options[0]).toHaveAttribute("aria-selected", "false");
  });

  it("opens at the roots listing (empty path) with no parent row and descends into a root", async () => {
    const requestedPaths: (string | null)[] = [];
    server.use(
      http.get("*/api/fs/browse", ({ request }) => {
        const path = new URL(request.url).searchParams.get("path");
        requestedPaths.push(path);
        if (path === "/data") {
          return HttpResponse.json([{ name: "movies", path: "/data/movies" }]);
        }
        return HttpResponse.json([{ name: "data", path: "/data" }]);
      }),
    );

    renderWithProviders(<BrowsePicker open onOpenChange={() => {}} onSelect={() => {}} />);

    expect(await screen.findByText("data")).toBeInTheDocument();
    expect(requestedPaths).toContain(null);
    expect(requestedPaths).not.toContain("/");
    expect(screen.queryByRole("button", { name: ".." })).not.toBeInTheDocument();

    await userEvent.dblClick(screen.getByText("data"));
    expect(await screen.findByText("movies")).toBeInTheDocument();
  });

  it("shows a retry path when the listing fails", async () => {
    server.use(
      http.get("*/api/fs/browse", () =>
        HttpResponse.json({ message: "permission denied" }, { status: 403 }),
      ),
    );

    renderWithProviders(
      <BrowsePicker open onOpenChange={() => {}} startPath="/data" onSelect={() => {}} />,
    );

    expect(await screen.findByRole("alert")).toHaveTextContent("permission denied");
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });
});

describe("BrowsePicker palette A contrast", () => {
  it("keeps the parent row's label at AA at rest and hovered", async () => {
    server.use(
      http.get("*/api/fs/browse", () =>
        HttpResponse.json([{ name: "movies", path: "/data/movies" }]),
      ),
    );
    renderWithProviders(
      <BrowsePicker open onOpenChange={() => {}} startPath="/data" onSelect={() => {}} />,
    );
    await screen.findByText("movies");
    const parent = screen.getByText("..").closest("button");
    for (const [state, variants] of AT_REST_AND_HOVERED) {
      expectText(`parent row ${state}`, classesOf(parent), surfaceOf(parent), { variants });
    }
  });
});
