import { describe, expect, it } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { useLocation, useNavigationType } from "react-router";

import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { useLibraryList, useListSort, type Lens } from "@/hooks/useLibraryList";

interface Item {
  id: number;
  name: string;
  missing: boolean;
}

type View = "all" | "missing";

const LENSES: readonly [Lens<Item, View>, ...Lens<Item, View>[]] = [
  { value: "all", label: "All", keeps: () => true },
  { value: "missing", label: "Missing", keeps: (item) => item.missing },
];
const nameOf = (item: Item) => ({ title: item.name });
const SORTS = [
  { value: "name", label: "Name" },
  { value: "size", label: "Size" },
] as const;

const ITEMS: Item[] = [
  { id: 1, name: "Sun Ra", missing: true },
  { id: 2, name: "Blu", missing: true },
  { id: 3, name: "Sunset Rubdown", missing: false },
];

function Probe({ searched = true }: { searched?: boolean }) {
  const list = useLibraryList({
    queryKey: ["probe"],
    queryFn: (signal) =>
      fetch(new URL("/api/probe", window.location.origin), { signal }).then(
        (res) => res.json() as Promise<Item[]>,
      ),
    lenses: LENSES,
    ...(searched ? { nameOf } : {}),
  });
  const [sort, setSort] = useListSort(SORTS);
  const location = useLocation();
  const navigation = useNavigationType();
  return (
    <div>
      <p>lens {list.lens}</p>
      <p>sort {sort}</p>
      <p>chips {list.chips.map((c) => `${c.label} ${String(c.count)}`).join(", ")}</p>
      <p>visible {list.visible.map((i) => i.name).join(", ")}</p>
      <p>url {location.search}</p>
      <p>navigation {navigation}</p>
      <button type="button" onClick={() => list.setLens("missing")}>
        missing
      </button>
      <button type="button" onClick={() => list.setLens("all")}>
        all
      </button>
      <button type="button" onClick={() => setSort("size")}>
        by size
      </button>
      <button type="button" onClick={list.clear}>
        clear
      </button>
      <input
        aria-label="search"
        value={list.search}
        onChange={(e) => list.setSearch(e.target.value)}
      />
    </div>
  );
}

function serveItems(items: readonly Item[] = ITEMS): { calls: () => number } {
  let calls = 0;
  server.use(
    http.get("/api/probe", () => {
      calls += 1;
      return HttpResponse.json(items);
    }),
  );
  return { calls: () => calls };
}

describe("useLibraryList", () => {
  it("counts every lens over one load", async () => {
    serveItems();
    renderWithProviders(<Probe />, ["/list"]);

    expect(await screen.findByText("chips All 3, Missing 2")).toBeInTheDocument();
    expect(screen.getByText("visible Sun Ra, Blu, Sunset Rubdown")).toBeInTheDocument();
  });

  it("reads the lens from the URL", async () => {
    serveItems();
    renderWithProviders(<Probe />, ["/list?lens=missing"]);
    expect(await screen.findByText("visible Sun Ra, Blu")).toBeInTheDocument();
  });

  it("falls back to the first lens for an unknown one", async () => {
    serveItems();
    renderWithProviders(<Probe />, ["/list?lens=gone"]);
    expect(await screen.findByText("lens all")).toBeInTheDocument();
  });

  it("filters by lens and search on the client, replacing the URL, with no new load", async () => {
    const { calls } = serveItems();
    renderWithProviders(<Probe />, ["/list"]);
    await screen.findByText("chips All 3, Missing 2");

    await userEvent.click(screen.getByRole("button", { name: "missing" }));
    await userEvent.type(screen.getByRole("textbox", { name: "search" }), "sun");

    expect(screen.getByText("visible Sun Ra")).toBeInTheDocument();
    expect(screen.getByText("chips All 2, Missing 1")).toBeInTheDocument();
    expect(screen.getByText("url ?lens=missing&q=sun")).toBeInTheDocument();
    expect(screen.getByText("navigation REPLACE")).toBeInTheDocument();
    expect(calls()).toBe(1);
  });

  it("finds a name without its accents, by the start of each word", async () => {
    serveItems([
      { id: 1, name: "La Fine Équipe", missing: false },
      { id: 2, name: "Lindstrøm", missing: false },
    ]);
    renderWithProviders(<Probe />, ["/list?q=equi+la"]);
    expect(await screen.findByText("visible La Fine Équipe")).toBeInTheDocument();
  });

  it("narrows nothing by the URL's search when the list has none", async () => {
    serveItems();
    renderWithProviders(<Probe searched={false} />, ["/list?q=zzzz"]);
    expect(await screen.findByText("visible Sun Ra, Blu, Sunset Rubdown")).toBeInTheDocument();
  });

  it("drops the default lens and an empty search from the URL", async () => {
    serveItems();
    renderWithProviders(<Probe />, ["/list?lens=missing&q=s"]);
    await screen.findByText("visible Sun Ra");

    await userEvent.click(screen.getByRole("button", { name: "all" }));
    await userEvent.clear(screen.getByRole("textbox", { name: "search" }));

    expect(screen.getByText("url")).toBeInTheDocument();
  });

  it("falls back to the first sort for an unknown one", async () => {
    serveItems();
    renderWithProviders(<Probe />, ["/list?sort=gone"]);
    expect(await screen.findByText("sort name")).toBeInTheDocument();
  });

  it("writes the sort with replace, keeping the lens and the search", async () => {
    serveItems();
    renderWithProviders(<Probe />, ["/list?lens=missing&q=sun"]);
    await screen.findByText("visible Sun Ra");

    await userEvent.click(screen.getByRole("button", { name: "by size" }));

    expect(screen.getByText("sort size")).toBeInTheDocument();
    expect(screen.getByText("url ?lens=missing&q=sun&sort=size")).toBeInTheDocument();
    expect(screen.getByText("navigation REPLACE")).toBeInTheDocument();
  });

  it("clears the lens, the search and the sort with replace", async () => {
    serveItems();
    renderWithProviders(<Probe />, ["/list?lens=missing&q=sun&sort=size"]);
    await screen.findByText("visible Sun Ra");

    await userEvent.click(screen.getByRole("button", { name: "clear" }));

    expect(screen.getByText("url")).toBeInTheDocument();
    expect(screen.getByText("sort name")).toBeInTheDocument();
    expect(screen.getByText("navigation REPLACE")).toBeInTheDocument();
  });
});
