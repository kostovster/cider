import { afterEach, describe, expect, it, vi } from "vitest";
import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";

import type { MissingSearchProgress } from "@/lib/api";
import { apiError, makeSearchMissingView } from "@/test/fixtures";
import { server } from "@/test/server";
import { mockupArtists, renderMusicInShell, serveArtists, stubDesktop } from "@/test/music";

const MISSING_ROUTE = "/admin/artists?lens=missing";

afterEach(() => {
  vi.unstubAllGlobals();
});

function progress(
  done: number,
  total: number,
  tally: Partial<MissingSearchProgress["tally"]> = {},
) {
  return {
    artists_done: done,
    artists_total: total,
    tally: makeSearchMissingView({ considered: 0, ...tally }),
  } satisfies MissingSearchProgress;
}

function renderMissing(start: () => Response | Promise<Response>) {
  const sockets: { send: (data: string) => void }[] = [];
  // Ten missing albums, one of them by The 2 Bears.
  const loads = serveArtists(mockupArtists("The 2 Bears", "Johnny Clarke"));
  server.use(http.post("/api/albums/search-missing", start));
  renderMusicInShell(MISSING_ROUTE, (client) => sockets.push(client));
  return {
    send: async (frame: unknown) => {
      await waitFor(() => expect(sockets).toHaveLength(1));
      act(() =>
        sockets[0]?.send(JSON.stringify({ type: "missing_search.progress", payload: frame })),
      );
    },
    loads: () => loads.length,
  };
}

async function noticeType(text: string): Promise<string | null | undefined> {
  return (await screen.findByText(text)).closest("li")?.getAttribute("data-type");
}

describe("Search all", () => {
  it("runs on the server, following its progress and partial tally, then confirms", async () => {
    stubDesktop();
    const run = renderMissing(() => HttpResponse.json(progress(0, 2), { status: 202 }));

    await userEvent.click(await screen.findByRole("button", { name: "Search all 10" }));

    const button = await screen.findByRole("button", { name: "Searching 0 of 2 artists" });
    expect(button).toBeDisabled();
    await run.send(progress(1, 2, { considered: 3, grabbed: 2 }));
    expect(await screen.findByRole("button", { name: "Searching 1 of 2 artists" })).toBeDisabled();
    expect(screen.getByRole("status")).toHaveTextContent(
      "Searching every missing album: 2 albums grabbed so far",
    );

    await run.send(progress(2, 2, { considered: 5, grabbed: 3, unreached: 1 }));

    expect(
      await noticeType(
        "Searched 2 artists: grabbed 3 albums, 1 album left for the background search",
      ),
    ).toBe("success");
    expect(screen.getByRole("button", { name: "Search all 10" })).toBeEnabled();
    await waitFor(() => expect(run.loads()).toBe(2));
  });

  it("ends in a plain notice when the run grabbed nothing", async () => {
    stubDesktop();
    const run = renderMissing(() => HttpResponse.json(progress(0, 2), { status: 202 }));

    await userEvent.click(await screen.findByRole("button", { name: "Search all 10" }));
    await screen.findByRole("button", { name: "Searching 0 of 2 artists" });
    await run.send(progress(2, 2, { considered: 5 }));

    expect(await noticeType("Searched 2 artists: grabbed 0 albums")).not.toBe("success");
  });

  it("names the searches that failed beside the run, not in a toast", async () => {
    stubDesktop();
    const run = renderMissing(() => HttpResponse.json(progress(0, 2), { status: 202 }));

    await userEvent.click(await screen.findByRole("button", { name: "Search all 10" }));
    await screen.findByRole("button", { name: "Searching 0 of 2 artists" });
    await run.send(progress(2, 2, { considered: 4, grabbed: 1, errored: 2 }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Search all: 2 searches failed");
  });

  it("says why a run could not start where it was asked for", async () => {
    stubDesktop();
    renderMissing(() =>
      apiError(409, "conflict", "a search of every missing album is already running"),
    );

    await userEvent.click(await screen.findByRole("button", { name: "Search all 10" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "a search of every missing album is already running",
    );
  });

  it("follows a run another tab started", async () => {
    stubDesktop();
    const run = renderMissing(() => HttpResponse.json(progress(0, 1), { status: 202 }));
    await screen.findByRole("button", { name: "Search all 10" });

    await run.send(progress(3, 106));

    expect(
      await screen.findByRole("button", { name: "Searching 3 of 106 artists" }),
    ).toBeDisabled();
  });

  it("is not stuck running when the run's last /ws frame lands before the 202 body", async () => {
    stubDesktop();
    let release: () => void = () => undefined;
    const responded = new Promise<void>((resolve) => {
      release = resolve;
    });
    let posted = false;
    const run = renderMissing(async () => {
      posted = true;
      await responded;
      return HttpResponse.json(progress(0, 1), { status: 202 });
    });

    await userEvent.click(await screen.findByRole("button", { name: "Search all 10" }));
    await waitFor(() => expect(posted).toBe(true));
    // The server spawns the run before answering: a one-artist run can finish first.
    await run.send(progress(0, 1));
    await run.send(progress(1, 1, { considered: 1, grabbed: 1 }));
    act(() => release());

    expect(await screen.findByText("Searched 1 artist: grabbed 1 album")).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Search all 10" })).toBeEnabled(),
    );
  });

  it("names every missing album in its label, whatever the search box narrows to", async () => {
    stubDesktop();
    renderMissing(() => HttpResponse.json(progress(0, 1), { status: 202 }));
    await screen.findByRole("button", { name: "Search all 10" });

    await userEvent.type(screen.getByRole("searchbox", { name: "Search artists" }), "2 Bears");

    expect(screen.getByRole("radio", { name: "Missing 1" })).toBeChecked();
    expect(screen.getByRole("button", { name: "Search all 10" })).toBeInTheDocument();
  });

  it("stays offered while a search matches no missing artist", async () => {
    stubDesktop();
    renderMissing(() => HttpResponse.json(progress(0, 1), { status: 202 }));
    await screen.findByRole("button", { name: "Search all 10" });

    await userEvent.type(screen.getByRole("searchbox", { name: "Search artists" }), "zzzz");

    expect(await screen.findByText("No artist matches “zzzz”")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Search all 10" })).toBeInTheDocument();
  });

  it("says in a plain notice at once that a start found nothing missing", async () => {
    stubDesktop();
    renderMissing(() => HttpResponse.json(progress(0, 0), { status: 202 }));

    await userEvent.click(await screen.findByRole("button", { name: "Search all 10" }));

    expect(await noticeType("Nothing missing to search")).not.toBe("success");
    expect(screen.getByRole("button", { name: "Search all 10" })).toBeEnabled();
  });

  it("drops a progress frame it cannot read", async () => {
    stubDesktop();
    const run = renderMissing(() => HttpResponse.json(progress(0, 1), { status: 202 }));
    await screen.findByRole("button", { name: "Search all 10" });

    await run.send({ artists_done: 3 });
    await run.send(progress(1, 2, { considered: 1 }));

    expect(await screen.findByRole("button", { name: "Searching 1 of 2 artists" })).toBeDisabled();
  });
});
