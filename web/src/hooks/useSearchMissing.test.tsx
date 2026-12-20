import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import { errorMessage } from "@/lib/api";
import {
  SEARCH_FAILED,
  useSearchMissing,
  type SearchMissingOptions,
  type SearchMissingTarget,
} from "@/hooks/useSearchMissing";
import { apiError, makeSearchMissingView as tally } from "@/test/fixtures";
import { server } from "@/test/server";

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
  const queryClient = new QueryClient({ defaultOptions: { mutations: { retry: false } } });
  const invalidate = vi.spyOn(queryClient, "invalidateQueries");
  render(
    <QueryClientProvider client={queryClient}>
      <Harness target={target} options={options} />
      <Toaster />
    </QueryClientProvider>,
  );
  return { invalidate, user: userEvent.setup() };
}

const ALBUM = { kind: "album", id: 31, title: "Take a Look Around (Remixes)" } as const;

describe("useSearchMissing", () => {
  it("runs an artist's search and confirms its tally", async () => {
    server.use(
      http.post("/api/artists/7/search-missing", () =>
        HttpResponse.json(tally({ considered: 2, grabbed: 1 })),
      ),
    );
    const { user } = renderHarness({ kind: "artist", id: 7 });

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Grabbed 1 missing album")).toBeInTheDocument();
  });

  it("runs one album's search and names the album", async () => {
    server.use(
      http.post("/api/albums/31/search-missing", () => HttpResponse.json(tally({ grabbed: 1 }))),
    );
    const { user } = renderHarness(ALBUM);

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Grabbed Take a Look Around (Remixes)")).toBeInTheDocument();
  });

  it("runs a movie's search, refetches the movies and Home, and fails on any error", async () => {
    server.use(
      http.post("/api/movies/4/search-missing", () => HttpResponse.json(tally({ grabbed: 1 }))),
    );
    const { user, invalidate } = renderHarness({ kind: "movie", id: 4 });

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Grabbed a release")).toBeInTheDocument();
    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["movies"],
      ["calendar"],
      ["home"],
      ["quality-profiles"],
    ]);
  });

  it("leads its toast with the caller's subject and refetches the caller's queries too", async () => {
    server.use(
      http.post("/api/movies/4/search-missing", () => HttpResponse.json(tally({ grabbed: 1 }))),
    );
    const { user, invalidate } = renderHarness(
      { kind: "movie", id: 4 },
      { subject: "Furiosa", alsoInvalidates: [["admin-requests", "approved"]] },
    );

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Furiosa: Grabbed a release")).toBeInTheDocument();
    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["movies"],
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
    const { user, invalidate } = renderHarness(
      { kind: "movie", id: 4 },
      { subject: "Furiosa", alsoInvalidates: [["admin-requests", "approved"]] },
    );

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
    const { user } = renderHarness({ kind: "movie", id: 4 });

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(SEARCH_FAILED);
  });

  it("runs a series' search and refetches the series and Home", async () => {
    server.use(
      http.post("/api/series/2/search-missing", () => HttpResponse.json(tally({ grabbed: 2 }))),
    );
    const { user, invalidate } = renderHarness({ kind: "series", id: 2 });

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByText("Grabbed 2 missing episodes")).toBeInTheDocument();
    expect(invalidate.mock.calls.map(([filters]) => filters?.queryKey)).toEqual([
      ["series"],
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
    const { user } = renderHarness({ kind: "artist", id: 7 });

    await user.click(screen.getByRole("button", { name: "Search missing" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("No download client is enabled.");
  });
});
