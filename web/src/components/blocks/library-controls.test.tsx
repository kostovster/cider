import type { ComponentType } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { HttpResponse } from "msw";

import type { AddTitleKind } from "@/store/add-title";
import { useUiStore } from "@/store";
import { apiError, makeMoviesMockup, makeSeriesListMockup } from "@/test/fixtures";
import { MUSIC_MOCKUP, htmlElement, serveMusicLists, stubDesktop } from "@/test/music";
import { renderWithProviders } from "@/test/render";
import { serveList } from "@/test/server";
import { PhoneSearchContext } from "@/components/primitives/phone-search-context";
import { Artists } from "@/routes/admin/Artists";
import { Movies } from "@/routes/admin/Movies";
import { Series } from "@/routes/admin/Series";

const NOW = new Date();
const MOVIES = makeMoviesMockup(NOW);
const SERIES = makeSeriesListMockup(NOW);

// What a page's list read answers besides its mockup: an empty library, or a resolver per load.
type ListAnswer = "empty" | (() => Response);

function listBody<T extends object>(
  list: ListAnswer | undefined,
  mockup: T[],
): T[] | (() => Response) {
  if (list === "empty") {
    return [];
  }
  return list ?? mockup;
}

interface ListPage {
  readonly name: string;
  readonly Page: ComponentType;
  readonly path: string;
  readonly serve: (list?: ListAnswer) => void;
  readonly mockup: () => Response;
  readonly firstTitle: string;
  readonly emptyTitle: string;
  readonly add: { readonly label: string; readonly kind: AddTitleKind };
}

const LISTS: readonly ListPage[] = [
  {
    name: "Movies",
    Page: Movies,
    path: "/admin/movies",
    serve: (list) => {
      serveList("/api/movies", listBody(list, MOVIES));
    },
    mockup: () => HttpResponse.json(MOVIES),
    firstTitle: "Wild Horse Nine",
    emptyTitle: "No movies yet",
    add: { label: "Add movie", kind: "movie" },
  },
  {
    name: "Series",
    Page: Series,
    path: "/admin/series",
    serve: (list) => {
      serveList("/api/series", listBody(list, SERIES));
    },
    mockup: () => HttpResponse.json(SERIES),
    firstTitle: "MobLand",
    emptyTitle: "No series yet",
    add: { label: "Add series", kind: "series" },
  },
  {
    name: "Music",
    Page: Artists,
    path: "/admin/artists",
    serve: (list) => {
      serveMusicLists(
        list === "empty"
          ? { artists: [], albums: [] }
          : { artists: listBody(list, MUSIC_MOCKUP.artists) },
      );
    },
    mockup: () => HttpResponse.json(MUSIC_MOCKUP.artists),
    firstTitle: "Sun Ra",
    emptyTitle: "No artists yet",
    add: { label: "Add artist", kind: "artist" },
  },
];

beforeEach(() => {
  useUiStore.getState().closeAddModal();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe.each(LISTS)(
  "the $name list",
  ({ Page, path, serve, mockup, firstTitle, emptyTitle, add }) => {
    const searchModal = { step: "search", kind: add.kind, query: "" };

    it("reads an empty library as the first run, with its Add button", async () => {
      serve("empty");
      renderWithProviders(<Page />, [path]);

      expect(await screen.findByText(emptyTitle)).toBeInTheDocument();
      await userEvent.click(htmlElement(screen.getAllByRole("button", { name: add.label }).at(-1)));
      expect(useUiStore.getState().addTitleModal).toEqual(searchModal);
    });

    it("reads a search that matches nothing as no matches, which Clear filters undoes", async () => {
      serve();
      renderWithProviders(<Page />, [`${path}?q=zzzz`]);

      expect(await screen.findByText("No matches")).toBeInTheDocument();
      await userEvent.click(screen.getByRole("button", { name: "Clear filters" }));
      expect(await screen.findByText(firstTitle)).toBeInTheDocument();
    });

    it("shows a failed load with a working Retry", async () => {
      let attempts = 0;
      serve(() => {
        attempts += 1;
        return attempts === 1 ? apiError(500, "internal", "boom") : mockup();
      });
      renderWithProviders(<Page />, [path]);

      expect(await screen.findByText("boom")).toBeInTheDocument();
      await userEvent.click(screen.getByRole("button", { name: "Retry" }));
      expect(await screen.findByText(firstTitle)).toBeInTheDocument();
    });

    it("keeps the phone title row to its Add button, without the global search the shell offers", async () => {
      serve();
      renderWithProviders(
        <PhoneSearchContext.Provider value={() => undefined}>
          <Page />
        </PhoneSearchContext.Provider>,
        [path],
      );

      expect(await screen.findByRole("button", { name: add.label })).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Open search" })).toBeNull();
    });

    it("opens its Add from the desktop header", async () => {
      stubDesktop();
      serve();
      renderWithProviders(<Page />, [path]);
      await screen.findByRole("table");

      await userEvent.click(screen.getByRole("button", { name: add.label }));

      expect(useUiStore.getState().addTitleModal).toEqual(searchModal);
    });
  },
);
