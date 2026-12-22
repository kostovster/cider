import { describe, expect, it, vi } from "vitest";
import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import { errorMessage } from "@/lib/api";
import type { SearchMissingTarget } from "@/lib/searchMissing";
import {
  SEARCH_FAILED,
  useSearchMissing,
  type SearchMissingOptions,
} from "@/hooks/useSearchMissing";
import { apiError, makeSearchMissingView as tally } from "@/test/fixtures";
import { renderWithProviders, testQueryClient } from "@/test/render";
import { server } from "@/test/server";
import { Location } from "@/test/where";

function Harness({
  target,
  options,
}: {
  target: SearchMissingTarget;
  options: SearchMissingOptions;
}) {
  const search = useSearchMissing(target, options);
  return (
    <>
      <button type="button" onClick={() => search.mutate()}>
        Search missing
      </button>
      {search.isError ? <p role="alert">{errorMessage(search.error, SEARCH_FAILED)}</p> : null}
      {search.isSuccess ? <p>done</p> : null}
    </>
  );
}

function renderHarness(target: SearchMissingTarget, options: SearchMissingOptions = {}) {
  const queryClient = testQueryClient();
  const invalidate = vi.spyOn(queryClient, "invalidateQueries");
  renderWithProviders(
    <>
      <Harness target={target} options={options} />
      <Location />
      <Toaster />
    </>,
    ["/admin/artists/7"],
    { queryClient },
  );
  return { invalidate, user: userEvent.setup() };
}

const ARTIST = { kind: "artist", id: 7, title: "Kaskade" } as const;
const ALBUM = { kind: "album", id: 31, title: "Take a Look Around (Remixes)" } as const;
const MOVIE = { kind: "movie", id: 4, title: "Furiosa", seeks: "file" } as const;

async function notice(text: string): Promise<HTMLElement> {
  const toast = (await screen.findByText(text)).closest("li");
  if (toast === null) {
    throw new Error(`no notice around ${text}`);
  }
  return toast;
}

describe("useSearchMissing", () => {
  it("opens Downloads from the notice's Show", async () => {
    server.use(
      http.post("/api/artists/7/search-missing", () =>
        HttpResponse.json(tally({ considered: 2, grabbed: 1 })),
      ),
    );
    const { user } = renderHarness(ARTIST);

    await user.click(screen.getByRole("button", { name: "Search missing" }));
    const found = await notice("Downloading 1 album by Kaskade");
    expect(found).toHaveAttribute("data-type", "success");
    await user.click(within(found).getByRole("button", { name: "Show" }));

    expect(screen.getByTestId("location")).toHaveTextContent(/^\/admin\/downloads$/);
  });

  it("raises a plain notice with no button when nothing was found", async () => {
    server.use(http.post("/api/albums/31/search-missing", () => HttpResponse.json(tally())));
    const { user } = renderHarness(ALBUM);

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    const found = await notice("Nothing found for “Take a Look Around (Remixes)”");
    expect(found).not.toHaveAttribute("data-type", "success");
    expect(within(found).queryByRole("button")).not.toBeInTheDocument();
  });

  it("runs a movie's search and refetches the movies and Home", async () => {
    server.use(
      http.post("/api/movies/4/search-missing", () => HttpResponse.json(tally({ grabbed: 1 }))),
    );
    const { user, invalidate } = renderHarness(MOVIE);

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Downloading “Furiosa”")).toBeInTheDocument();
    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["movies"],
      ["library-search"],
      ["calendar"],
      ["home"],
      ["quality-profiles"],
    ]);
  });

  it("refetches the caller's queries too", async () => {
    server.use(
      http.post("/api/movies/4/search-missing", () => HttpResponse.json(tally({ grabbed: 1 }))),
    );
    const { user, invalidate } = renderHarness(MOVIE, {
      alsoInvalidates: [["admin-requests", "approved"]],
    });

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("done")).toBeInTheDocument();
    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["movies"],
      ["library-search"],
      ["calendar"],
      ["home"],
      ["quality-profiles"],
      ["admin-requests", "approved"],
    ]);
  });

  it("refetches only the caller's queries after a failed run", async () => {
    server.use(
      http.post("/api/movies/4/search-missing", () =>
        HttpResponse.json(tally({ considered: 1, errored: 1 })),
      ),
    );
    const { user, invalidate } = renderHarness(MOVIE, {
      alsoInvalidates: [["admin-requests", "approved"]],
    });

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(SEARCH_FAILED);
    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["admin-requests", "approved"],
    ]);
  });

  it("fails a movie's search whose one search errored", async () => {
    server.use(
      http.post("/api/movies/4/search-missing", () =>
        HttpResponse.json(tally({ errored: 1, grabbed: 1 })),
      ),
    );
    const { user } = renderHarness(MOVIE);

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(SEARCH_FAILED);
  });

  it("runs a series' search and refetches the series and Home", async () => {
    server.use(
      http.post("/api/series/2/search-missing", () => HttpResponse.json(tally({ grabbed: 2 }))),
    );
    const { user, invalidate } = renderHarness({ kind: "series", id: 2, title: "MobLand" });

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Downloading 2 releases for “MobLand”")).toBeInTheDocument();
    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["series"],
      ["library-search"],
      ["calendar"],
      ["home"],
      ["quality-profiles"],
    ]);
  });

  it("refetches the music pages and Home after a run", async () => {
    server.use(http.post("/api/albums/31/search-missing", () => HttpResponse.json(tally())));
    const { user, invalidate } = renderHarness(ALBUM);

    await user.click(screen.getByRole("button", { name: "Search missing" }));
    await screen.findByText("done");

    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["artists"],
      ["albums"],
      ["library-search"],
      ["calendar"],
      ["home"],
      ["quality-profiles"],
    ]);
  });

  it("fails, with no toast, when every search errored", async () => {
    server.use(
      http.post("/api/albums/31/search-missing", () =>
        HttpResponse.json(tally({ considered: 1, errored: 1 })),
      ),
    );
    const { user, invalidate } = renderHarness(ALBUM);

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(SEARCH_FAILED);
    expect(screen.queryByText(/Take a Look Around/)).not.toBeInTheDocument();
    expect(invalidate).not.toHaveBeenCalled();
  });

  it("fails with the server's words on an HTTP error", async () => {
    server.use(
      http.post("/api/artists/7/search-missing", () =>
        apiError(503, "unavailable", "No download client is enabled."),
      ),
    );
    const { user } = renderHarness(ARTIST);

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("No download client is enabled.");
  });
});
