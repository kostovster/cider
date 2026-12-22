import { beforeEach, describe, expect, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { Toaster } from "sonner";

import type { IndexerFailureView, IndexerView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { server } from "@/test/server";
import {
  clientHoldingHome,
  renderWithProviders,
  staleHomeReads,
  testQueryClient,
} from "@/test/render";
import { stubDesktop } from "@/test/music";
import {
  HD_ENGLISH,
  NO_INDEXER_USE,
  PIRATE_BAY,
  apiError,
  makeReleasePickerMockup,
  makeReleaseSearch,
  makeReleaseView,
} from "@/test/fixtures";
import {
  ReleasePicker,
  ReleasePickerDialog,
  type ReleaseTarget,
} from "@/components/blocks/release-picker";
import {
  classesOf,
  expectMark,
  expectText,
  REST,
  stateColour,
  surfaceOf,
  THEME_NAMES,
  token,
} from "@/test/contrast";

const INDEXER: IndexerView = {
  ...NO_INDEXER_USE,
  auth_kind: "none",
  categories: ["2000"],
  created_at: 1700000000,
  enabled: true,
  has_secret: false,
  id: 1,
  kind: "the_pirate_bay",
  name: "tpb",
  priority: 1,
  url: "https://tpb.example",
};

const NZB_INDEXER: IndexerView = {
  ...INDEXER,
  auth_kind: "api_key",
  has_secret: true,
  id: 2,
  kind: "newznab",
  name: "nzbgeek",
  url: "https://nzbgeek.example",
};

// Entity targets search only on an explicit request — click the gate.
async function startSearch() {
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Search now" }));
}

const TIMED_OUT: IndexerFailureView = { indexer: "MixtapeTorrent", reason: "deadline has elapsed" };

const PICKERS: ReadonlyArray<{
  name: string;
  target: ReleaseTarget;
  method: "get" | "post";
  route: string;
}> = [
  {
    name: "series",
    target: { kind: "series", id: 1 },
    method: "post",
    route: "/api/series/1/search",
  },
  {
    name: "season",
    target: { kind: "season", seriesId: 1, seasonNumber: 2 },
    method: "post",
    route: "/api/series/1/seasons/2/search",
  },
  {
    name: "episode",
    target: { kind: "episode", seriesId: 1, episodeId: 9 },
    method: "post",
    route: "/api/series/1/episodes/9/search",
  },
  {
    name: "album",
    target: { kind: "album", artistId: 1, albumId: 2 },
    method: "post",
    route: "/api/artists/1/albums/2/search",
  },
  { name: "query", target: { kind: "query", text: "dune" }, method: "get", route: "/api/search" },
];

function listRowOf(element: HTMLElement): HTMLElement {
  const row = element.closest("li");
  if (row === null) {
    throw new Error("the release sits in a list row");
  }
  return row;
}

describe("ReleasePicker", () => {
  // Every search also reads the indexer list (it names the Usenet indexers).
  beforeEach(() => server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER]))));

  it.each(PICKERS)(
    "$name target: names the indexer that failed and still lists the others' releases",
    async ({ target, method, route }) => {
      const answer = () => HttpResponse.json(makeReleaseSearch([makeReleaseView()], [TIMED_OUT]));
      server.use(method === "get" ? http.get(route, answer) : http.post(route, answer));

      renderWithProviders(<ReleasePicker target={target} />);
      if (target.kind !== "query") await startSearch();

      expect(await screen.findByText(makeReleaseView().title)).toBeInTheDocument();
      expect(
        screen.getByText("1 indexer didn’t answer, so its releases are missing here"),
      ).toBeInTheDocument();
      expect(screen.getByText("MixtapeTorrent").closest("li")).toHaveTextContent(
        "MixtapeTorrent · deadline has elapsed",
      );
    },
  );

  it("names every failed indexer above the empty state when none answered", async () => {
    server.use(
      http.post("/api/series/1/search", () =>
        HttpResponse.json(
          makeReleaseSearch(
            [],
            [TIMED_OUT, { indexer: "rutracker", reason: "indexer auth failed: login wall" }],
          ),
        ),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);
    await startSearch();

    expect(
      await screen.findByText("2 indexers didn’t answer, so their releases are missing here"),
    ).toBeInTheDocument();
    expect(screen.getByText("rutracker").closest("li")).toHaveTextContent(
      "rutracker · indexer auth failed: login wall",
    );
    expect(screen.getByText("No releases found")).toBeInTheDocument();
  });

  it("names each source that sat out the search and why", async () => {
    const tomorrow = new Date();
    tomorrow.setDate(tomorrow.getDate() + 1);
    tomorrow.setHours(17, 20, 0, 0);
    const at17 = Math.floor(tomorrow.getTime() / 1000);
    server.use(
      http.post("/api/series/1/search", () =>
        HttpResponse.json(
          makeReleaseSearch(
            [makeReleaseView()],
            [],
            [
              { indexer: "The Pirate Bay", cause: "rate_limited", until: at17 },
              { indexer: "Dead", cause: "unreachable", until: at17 },
            ],
          ),
        ),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);
    await startSearch();

    expect(
      await screen.findByText("2 indexers sat out this search, so their releases are missing here"),
    ).toBeInTheDocument();
    expect(screen.getByText("The Pirate Bay").closest("li")).toHaveTextContent(
      /^The Pirate Bay · slowed down by the site until \d+ \w+ 17:20$/,
    );
    expect(screen.getByText("Dead").closest("li")).toHaveTextContent("Dead · can't be reached");
  });

  it("series target: does not hit the indexers until Search now is clicked", async () => {
    let searches = 0;
    server.use(
      http.post("/api/series/1/search", () => {
        searches += 1;
        return HttpResponse.json(makeReleaseSearch([makeReleaseView()]));
      }),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);

    expect(await screen.findByRole("button", { name: "Search now" })).toBeInTheDocument();
    expect(searches).toBe(0);
    await startSearch();
    await waitFor(() => expect(searches).toBe(1));
  });

  it("keeps a blocklisted release in its place with a Blocklisted chip and Grab anyway", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));
    server.use(
      http.get("/api/search", () =>
        HttpResponse.json(
          makeReleaseSearch([
            makeReleaseView({
              release_id: "blocked",
              title: "Blocked Release",
              blocklisted: true,
            }),
            makeReleaseView({
              release_id: "clean",
              title: "Clean Release",
              blocklisted: false,
            }),
          ]),
        ),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "dune" }} />);

    const blockedRow = (await screen.findByText("Blocked Release")).closest("li");
    if (!blockedRow) throw new Error("expected the blocklisted release to render a row");
    // The blocklisted row carries the badge…
    expect(within(blockedRow).getByText("Blocklisted")).toBeInTheDocument();
    // …and its Grab button stays enabled — the point is an INFORMED
    // override, not a block: an explicit operator grab is still allowed.
    expect(
      within(blockedRow).getByRole("button", { name: "Grab anyway Blocked Release" }),
    ).toBeEnabled();

    // A clean row shows no badge.
    const cleanRow = screen.getByText("Clean Release").closest("li");
    if (!cleanRow) throw new Error("expected the clean release to render a row");
    expect(within(cleanRow).queryByText("Blocklisted")).toBeNull();
    expect(within(cleanRow).getByRole("button", { name: "Grab Clean Release" })).toBeEnabled();
    // The server's rank stands: the blocklisted release keeps its first place.
    const rows = screen.getAllByRole("listitem").map((row) => row.textContent ?? "");
    expect(rows.findIndex((t) => t.includes("Blocked Release"))).toBeLessThan(
      rows.findIndex((t) => t.includes("Clean Release")),
    );
  });

  it("flags a pack release with a Pack badge and leaves non-pack rows unbadged", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));
    server.use(
      http.get("/api/search", () =>
        HttpResponse.json(
          makeReleaseSearch([
            makeReleaseView({
              release_id: "pack",
              title: "Artist Discography Pack",
              pack: true,
            }),
            makeReleaseView({
              release_id: "single",
              title: "Single Album Release",
              pack: false,
            }),
          ]),
        ),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "artist" }} />);

    const packRow = (await screen.findByText("Artist Discography Pack")).closest("li");
    if (!packRow) throw new Error("expected the pack release to render a row");
    expect(within(packRow).getByText("Pack")).toBeInTheDocument();

    const singleRow = screen.getByText("Single Album Release").closest("li");
    if (!singleRow) throw new Error("expected the single-album release to render a row");
    expect(within(singleRow).queryByText("Pack")).toBeNull();
  });

  it("a release with no reported seeders says so and keeps the server's rank", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER, NZB_INDEXER])));
    server.use(
      http.get("/api/search", () =>
        HttpResponse.json(
          makeReleaseSearch([
            makeReleaseView({ release_id: "few", title: "Few Seeders", seeders: 3 }),
            makeReleaseView({
              release_id: "nzb",
              title: "Usenet Copy",
              seeders: null,
              served_by: "nzbgeek",
              indexers: ["nzbgeek"],
            }),
            makeReleaseView({ release_id: "many", title: "Many Seeders", seeders: 90 }),
          ]),
        ),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "dune" }} />);

    const usenetRow = (await screen.findByText("Usenet Copy")).closest("li");
    if (!usenetRow) throw new Error("expected the Usenet release to render a row");
    expect(within(usenetRow).getByText("No seeder count")).toBeInTheDocument();

    // The first word of each row's release title, top to bottom.
    const order = screen
      .getAllByRole("listitem")
      .map((row) => (row.textContent ?? "").split(" ")[0]);
    expect(order).toEqual(["Few", "Usenet", "Many"]);
    expect(screen.getByText("Best match first")).toBeInTheDocument();
  });

  it.each(["desktop", "phone"] as const)(
    "the picker offers no sort control (%s) and keeps the served order",
    async (layout) => {
      if (layout === "desktop") stubDesktop();
      server.use(
        http.get("/api/search", () =>
          HttpResponse.json(
            makeReleaseSearch([
              makeReleaseView({ release_id: "few", title: "Few Seeders", seeders: 3 }),
              makeReleaseView({ release_id: "none", title: "None Reported", seeders: null }),
              makeReleaseView({ release_id: "many", title: "Many Seeders", seeders: 90 }),
            ]),
          ),
        ),
      );

      renderWithProviders(
        <ReleasePickerDialog
          target={{ kind: "query", text: "dune" }}
          subject="dune"
          onClose={() => {}}
        />,
      );
      const dialog = await screen.findByRole("dialog", { name: "Releases" });
      await within(dialog).findByText("Few Seeders");

      expect(within(dialog).queryByRole("button", { name: /^Sort/ })).toBeNull();
      expect(within(dialog).queryByRole("button", { name: "Best match" })).toBeNull();
      const order = within(within(dialog).getByRole("list", { name: "Releases" }))
        .getAllByRole("listitem")
        .map((row) => (row.textContent ?? "").split(" ")[0]);
      expect(order).toEqual(["Few", "None", "Many"]);
    },
  );

  it("a release from Usenet indexers carries a Usenet tag", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER, NZB_INDEXER])));
    server.use(
      http.get("/api/search", () =>
        HttpResponse.json(
          makeReleaseSearch([
            makeReleaseView({
              release_id: "nzb",
              title: "Usenet Only",
              seeders: null,
              served_by: "nzbgeek",
              indexers: ["nzbgeek"],
            }),
            makeReleaseView({
              release_id: "mixed",
              title: "Seen On Both",
              served_by: "nzbgeek",
              indexers: ["nzbgeek", "tpb"],
            }),
          ]),
        ),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "dune" }} />);

    const usenetRow = (await screen.findByText("Usenet Only")).closest("li");
    if (!usenetRow) throw new Error("expected the Usenet release to render a row");
    expect(within(usenetRow).getByText("Usenet")).toBeInTheDocument();
    const mixedRow = screen.getByText("Seen On Both").closest("li");
    if (!mixedRow) throw new Error("expected the mixed release to render a row");
    expect(within(mixedRow).queryByText("Usenet")).toBeNull();
  });

  it("a torrent and a Usenet copy of one release are two rows", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER, NZB_INDEXER])));
    server.use(
      http.get("/api/search", () =>
        HttpResponse.json(
          makeReleaseSearch([
            makeReleaseView({
              release_id: "torrent-copy",
              title: "Dune.2021.1080p.WEB-DL",
              indexers: ["tpb"],
            }),
            makeReleaseView({
              release_id: "usenet-copy",
              title: "Dune.2021.1080p.WEB-DL",
              seeders: null,
              served_by: "nzbgeek",
              indexers: ["nzbgeek"],
            }),
          ]),
        ),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "dune" }} />);

    const copies = await screen.findAllByText("Dune.2021.1080p.WEB-DL");
    expect(copies).toHaveLength(2);
    const tagged = copies.map((title) => within(listRowOf(title)).queryByText("Usenet") !== null);
    expect(tagged.sort()).toEqual([false, true]);
  });

  it("labels video and audio quality tiers instead of showing their enum names", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));
    server.use(
      http.get("/api/search", () =>
        HttpResponse.json(
          makeReleaseSearch([
            makeReleaseView({ release_id: "video", title: "Video Release", quality: "WebDl1080p" }),
            makeReleaseView({ release_id: "audio", title: "Audio Release", quality: "Mp3_320" }),
            makeReleaseView({
              release_id: "novel",
              title: "Novel Release",
              quality: "SomeFutureTier",
            }),
          ]),
        ),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "anything" }} />);

    const tierOf = async (title: string) => {
      const row = (await screen.findByText(title)).closest("li");
      if (!row) throw new Error(`expected ${title} to render a row`);
      return row;
    };
    expect(within(await tierOf("Video Release")).getByText("WEB-DL 1080p")).toBeInTheDocument();
    expect(within(await tierOf("Audio Release")).getByText("MP3-320")).toBeInTheDocument();
    expect(within(await tierOf("Novel Release")).getByText("SomeFutureTier")).toBeInTheDocument();
  });

  it("season target: grabs at once through the scoped route", async () => {
    const user = userEvent.setup();
    server.use(
      http.post("/api/series/1/seasons/2/search", () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView()])),
      ),
    );
    let grabbed: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/series/1/seasons/2/grab", async ({ request }) => {
        grabbed = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ external_id: "h2" });
      }),
    );

    renderWithProviders(
      <ReleasePicker target={{ kind: "season", seriesId: 1, seasonNumber: 2 }} />,
    );
    await startSearch();
    await screen.findByText(makeReleaseView().title);

    await user.click(screen.getByRole("button", { name: /Grab/ }));

    await waitFor(() => expect(grabbed).not.toBeNull());
    expect(grabbed).toMatchObject({
      release_id: "tv1",
      download_url: "magnet:?xt=urn:btih:tv1",
      indexer: "tpb",
    });
  });

  it("series target: labels the grab with the indexer whose link it sends", async () => {
    const user = userEvent.setup();
    const merged = makeReleaseView({ indexers: ["alpha", "beta"], served_by: "beta" });
    server.use(
      http.post("/api/series/1/search", () => HttpResponse.json(makeReleaseSearch([merged]))),
    );
    let grabbed: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/series/1/grab", async ({ request }) => {
        grabbed = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ external_id: "h2" });
      }),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);
    await startSearch();
    await screen.findByText(merged.title);

    await user.click(screen.getByRole("button", { name: /Grab/ }));

    await waitFor(() => expect(grabbed).not.toBeNull());
    expect(grabbed).toMatchObject({ download_url: merged.download_url, indexer: "beta" });
  });

  it("episode target: grabs through the episode-scoped route", async () => {
    const user = userEvent.setup();
    server.use(
      http.post("/api/series/1/episodes/9/search", () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView()])),
      ),
    );
    let grabbedUrl = "";
    server.use(
      http.post("/api/series/1/episodes/9/grab", ({ request }) => {
        grabbedUrl = request.url;
        return HttpResponse.json({ external_id: "h3" });
      }),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "episode", seriesId: 1, episodeId: 9 }} />);
    await startSearch();
    await screen.findByText(makeReleaseView().title);

    await user.click(screen.getByRole("button", { name: /Grab/ }));

    await waitFor(() => expect(grabbedUrl).not.toBe(""));
    expect(grabbedUrl).toContain("/api/series/1/episodes/9/grab");
  });

  it("album target: does not echo the match-time audio-file count into the grab payload", async () => {
    const user = userEvent.setup();
    server.use(
      http.post("/api/artists/1/albums/2/search", () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView({ expected_audio_count: 12 })])),
      ),
    );
    let grabbed: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/artists/1/albums/2/grab", async ({ request }) => {
        grabbed = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ id: 1, release_id: "tv1", status: "grabbed" }, { status: 201 });
      }),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "album", artistId: 1, albumId: 2 }} />);
    await startSearch();
    await screen.findByText(makeReleaseView().title);

    await user.click(screen.getByRole("button", { name: /Grab/ }));

    await waitFor(() => expect(grabbed).not.toBeNull());
    // The count gate now reads the server-persisted match-time expectation,
    // so the SPA must not echo a client-controlled count back into the grab.
    expect(grabbed).toMatchObject({ release_id: "tv1" });
    expect(grabbed).not.toHaveProperty("expected_audio_count");
  });

  it("a grab for a movie marks Home and the calendar stale and leaves the picker's search alone", async () => {
    const user = userEvent.setup();
    server.use(
      http.post("/api/movies/7/search", () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView()])),
      ),
      http.post("/api/movies/7/grab", () =>
        HttpResponse.json({ id: 1, release_id: "tv1", status: "grabbed" }, { status: 201 }),
      ),
    );
    const queryClient = clientHoldingHome();
    renderWithProviders(<ReleasePicker target={{ kind: "movie", id: 7 }} />, ["/"], {
      queryClient,
    });
    await startSearch();
    await screen.findByText(makeReleaseView().title);

    await user.click(screen.getByRole("button", { name: /Grab/ }));

    await waitFor(() =>
      expect({
        stale: staleHomeReads(queryClient),
        picker: queryClient.getQueryState(queryKeys.releasePicker.movie(7))?.isInvalidated,
      }).toEqual({ stale: { home: true, calendar: true }, picker: false }),
    );
  });

  it("album target: a pack row's grab tells the server it is a pack", async () => {
    const user = userEvent.setup();
    server.use(
      http.post("/api/artists/1/albums/2/search", () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView({ pack: true })])),
      ),
    );
    let grabbed: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/artists/1/albums/2/grab", async ({ request }) => {
        grabbed = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ id: 1, release_id: "tv1", status: "grabbed" }, { status: 201 });
      }),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "album", artistId: 1, albumId: 2 }} />);
    await startSearch();
    await screen.findByText(makeReleaseView().title);

    await user.click(screen.getByRole("button", { name: /Grab/ }));

    await waitFor(() => expect(grabbed).not.toBeNull());
    expect(grabbed).toEqual({
      release_id: "tv1",
      title: makeReleaseView().title,
      download_url: makeReleaseView().download_url,
      indexer: "tpb",
      pack: true,
    });
  });

  it("query target: searches free-text with category + indexer scope, then grabs with a hint", async () => {
    const user = userEvent.setup();
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));
    let requestedUrl = "";
    server.use(
      http.get("/api/search", ({ request }) => {
        requestedUrl = request.url;
        return HttpResponse.json(makeReleaseSearch([makeReleaseView({ title: "Free text hit" })]));
      }),
    );
    let grabbed: Record<string, unknown> | null = null;
    server.use(
      http.post("/api/grab", async ({ request }) => {
        grabbed = (await request.json()) as Record<string, unknown>;
        return HttpResponse.json({ id: 1, release_id: "tv1", status: "grabbed" }, { status: 201 });
      }),
    );

    function Harness() {
      return (
        <ReleasePicker
          target={{ kind: "query", text: "dune", category: "5000", indexers: [] }}
          showQueryControls
        />
      );
    }

    renderWithProviders(<Harness />);

    expect(await screen.findByText("Free text hit")).toBeInTheDocument();
    const url = new URL(requestedUrl);
    expect(url.searchParams.get("query")).toBe("dune");
    expect(url.searchParams.get("category")).toBe("5000");
    expect(screen.getByRole("button", { name: "tpb" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: /Grab/ }));
    const dialog = await screen.findByRole("dialog");
    await user.type(within(dialog).getByLabelText("Target hint (optional)"), "movies");
    await user.click(within(dialog).getByRole("button", { name: "Grab" }));

    await waitFor(() => expect(grabbed).not.toBeNull());
    expect(grabbed).toMatchObject({
      release_id: "tv1",
      download_url: "magnet:?xt=urn:btih:tv1",
      target: { hint: "movies" },
    });
    // cider files every download under its one category, so the body names none.
    expect(grabbed).not.toHaveProperty("category");
  });

  it("query target: the hint dialog keeps its typed hint across a re-read of the search", async () => {
    const user = userEvent.setup();
    const target = {
      kind: "query" as const,
      text: "dune",
      category: "5000",
      indexers: [] as string[],
    };
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([INDEXER])),
      http.get("/api/search", () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView({ title: "Free text hit" })])),
      ),
    );
    const queryClient = testQueryClient();
    renderWithProviders(<ReleasePicker target={target} showQueryControls />, ["/"], {
      queryClient,
    });
    await user.click(await screen.findByRole("button", { name: "Grab Free text hit" }));
    const dialog = await screen.findByRole("dialog");
    await user.type(within(dialog).getByLabelText("Target hint (optional)"), "movies");

    await queryClient.refetchQueries({ queryKey: queryKeys.releasePicker.query(target) });

    await waitFor(() =>
      expect(queryClient.getQueryState(queryKeys.releasePicker.query(target))?.fetchStatus).toBe(
        "idle",
      ),
    );
    expect(screen.getByLabelText("Target hint (optional)")).toHaveValue("movies");
  });

  it("query target: shows a distinct empty state when no indexers are configured", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([])));
    server.use(http.get("/api/search", () => HttpResponse.json(makeReleaseSearch([]))));

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "dune" }} />);

    expect(await screen.findByText("No indexers configured")).toBeInTheDocument();
    expect(screen.queryByText("No releases found")).not.toBeInTheDocument();
  });

  it("query target: shows no-matches when indexers exist but nothing matched", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));
    server.use(http.get("/api/search", () => HttpResponse.json(makeReleaseSearch([]))));

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "dune" }} />);

    expect(await screen.findByText("No releases found")).toBeInTheDocument();
    expect(screen.queryByText("No indexers configured")).not.toBeInTheDocument();
  });

  it("detail target: zero configured indexers shows the distinct empty state", async () => {
    // A DETAIL-page release search (not the interactive query path) with no
    // indexers configured must not read as "no matches".
    server.use(http.get("/api/indexers", () => HttpResponse.json([])));
    server.use(http.post("/api/series/1/search", () => HttpResponse.json(makeReleaseSearch([]))));

    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);
    await startSearch();

    expect(await screen.findByText("No indexers configured")).toBeInTheDocument();
    expect(screen.queryByText("No releases found")).not.toBeInTheDocument();
    expect(screen.getByRole("link", { name: /indexer settings/i })).toHaveAttribute(
      "href",
      "/admin/settings/sources#indexers",
    );
  });

  it("detail target: with indexers configured, empty results read as no-matches", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));
    server.use(http.post("/api/series/1/search", () => HttpResponse.json(makeReleaseSearch([]))));

    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);
    await startSearch();

    expect(await screen.findByText("No releases found")).toBeInTheDocument();
    expect(screen.queryByText("No indexers configured")).not.toBeInTheDocument();
  });

  it("renders the empty state when no releases are found", async () => {
    // A search that resolves empty now probes the indexer list to disambiguate;
    // with an indexer configured this stays a plain no-matches state.
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));
    server.use(http.post("/api/series/1/search", () => HttpResponse.json(makeReleaseSearch([]))));

    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);
    await startSearch();

    expect(await screen.findByText("No releases found")).toBeInTheDocument();
  });

  it("renders the error state with a retry on search failure", async () => {
    const user = userEvent.setup();
    let calls = 0;
    server.use(
      http.post("/api/series/1/search", () => {
        calls += 1;
        if (calls === 1) {
          return apiError(502, "upstream", "indexer unreachable");
        }
        return HttpResponse.json(makeReleaseSearch([makeReleaseView()]));
      }),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);
    await startSearch();

    expect(await screen.findByText("indexer unreachable")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText(makeReleaseView().title)).toBeInTheDocument();
  });

  it("names the failed search, not the server, when the search fails internally", async () => {
    server.use(
      http.post("/api/series/1/seasons/1/search", () =>
        apiError(500, "internal", "The library could not be read."),
      ),
    );

    renderWithProviders(
      <ReleasePicker target={{ kind: "season", seriesId: 1, seasonNumber: 1 }} autoSearch />,
    );

    expect(await screen.findByText("Release search failed")).toBeInTheDocument();
    expect(screen.getByText("The search for season 1 could not run.")).toBeInTheDocument();
    expect(screen.queryByText("The library could not be read.")).toBeNull();
  });

  it("names season 0 the specials before searching", async () => {
    renderWithProviders(
      <ReleasePicker target={{ kind: "season", seriesId: 1, seasonNumber: 0 }} />,
    );

    expect(
      await screen.findByText("Search the enabled indexers for specials."),
    ).toBeInTheDocument();
  });

  it("query target: prompts for a query before searching", async () => {
    server.use(http.get("/api/indexers", () => HttpResponse.json([])));

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "" }} showQueryControls />);

    expect(await screen.findByText("Search any release")).toBeInTheDocument();
  });

  it("scrolls a long result set inside the dialog body, so the dialog header stays in view", async () => {
    const many = Array.from({ length: 20 }, (_, i) =>
      makeReleaseView({ release_id: `rel-${i}`, title: `Release ${i}` }),
    );
    server.use(http.get("/api/search", () => HttpResponse.json(makeReleaseSearch(many))));
    stubDesktop();

    renderWithProviders(
      <ReleasePickerDialog
        target={{ kind: "query", text: "dune" }}
        subject="dune"
        onClose={() => {}}
      />,
    );

    // Every row renders: the dialog bounds its height, it does not page rows away.
    expect(await screen.findByText("Release 0")).toBeInTheDocument();
    expect(screen.getByText("Release 19")).toBeInTheDocument();
    const list = screen.getByRole("list", { name: "Releases" });
    expect(list.closest(".overflow-y-auto")).not.toBeNull();
    expect(
      screen.getByRole("heading", { name: "Releases" }).closest(".overflow-y-auto"),
    ).toBeNull();
  });

  it("wraps a long unbroken release title inside its row", async () => {
    const title =
      "The_Allergies--Tear_The_Place_Up-JAL395-WEB-2023-OMA-Bonus_Disc_Remastered_Edition";
    server.use(http.get("/api/indexers", () => HttpResponse.json([INDEXER])));
    server.use(
      http.get("/api/search", () =>
        HttpResponse.json(makeReleaseSearch([makeReleaseView({ title })])),
      ),
    );

    renderWithProviders(<ReleasePicker target={{ kind: "query", text: "allergies" }} />);

    const name = await screen.findByText(title);
    expect(name).toHaveClass("font-mono", "wrap-anywhere");
    expect(name.className).not.toMatch(/(^|\s)truncate(\s|$)/);
  });
});

describe("ReleasePicker palette A contrast", () => {
  it("keeps the failed-indexer lines at AA on their tint", async () => {
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([INDEXER])),
      http.post("/api/series/1/search", () =>
        HttpResponse.json(makeReleaseSearch([], [TIMED_OUT])),
      ),
    );
    renderWithProviders(<ReleasePicker target={{ kind: "series", id: 1 }} />);
    await startSearch();
    const lines = (await screen.findByText("MixtapeTorrent")).closest("ul");
    expectText("failed indexer line", classesOf(lines), surfaceOf(lines));
  });

  it("marks a selected indexer filter with the link token at 3:1 in a dialog", async () => {
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([INDEXER])),
      http.get("/api/search", () => HttpResponse.json(makeReleaseSearch([]))),
    );
    renderWithProviders(
      <ReleasePicker target={{ kind: "query", text: "dune", indexers: [] }} showQueryControls />,
    );
    const badge = await screen.findByRole("button", { name: "tpb" });
    expect(badge).toHaveAttribute("aria-pressed", "true");
    const classes = classesOf(badge);
    for (const theme of THEME_NAMES) {
      expect(stateColour(theme, classes, "bg", REST), `${theme} selected indexer fill`).toBe(
        token(theme, "--link"),
      );
    }
    expectMark("selected indexer against the dialog", classes, ["--card"]);
    expectText("selected indexer label", classes, ["--card"]);
  });
});

describe("ReleasePickerDialog, the R2-05 season packs", () => {
  const NOW_MS = Date.now();

  function stubSeason(
    grab: () => Response | Promise<Response> = () => HttpResponse.json({ external_id: "h1" }),
  ) {
    const grabbed: unknown[] = [];
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([PIRATE_BAY])),
      http.get("/api/quality-profiles", () => HttpResponse.json([HD_ENGLISH])),
      http.post("/api/series/1/seasons/1/search", () =>
        HttpResponse.json(makeReleasePickerMockup(NOW_MS)),
      ),
      http.post("/api/series/1/seasons/1/grab", async ({ request }) => {
        grabbed.push(await request.json());
        return grab();
      }),
    );
    return grabbed;
  }

  function renderSeason() {
    renderWithProviders(
      <ReleasePickerDialog
        target={{ kind: "season", seriesId: 1, seasonNumber: 1 }}
        subject="MobLand · season 1 packs"
        profileId={HD_ENGLISH.id}
        onClose={() => {}}
      />,
    );
  }

  const rowOf = (dialog: HTMLElement, name: string) => {
    const row = within(dialog).getByText(name).closest("li");
    if (!row) throw new Error(`expected ${name} to render a row`);
    return row;
  };

  it("names the indexers that did not answer above where the results came from", async () => {
    stubSeason();
    stubDesktop();
    renderSeason();

    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(
      await within(dialog).findByText(
        "MobLand · season 1 packs · HD English wants WEB-DL 1080p in English",
      ),
    ).toBeInTheDocument();
    const notice = await within(dialog).findByRole("status");
    expect(notice).toHaveTextContent(
      "2 indexers didn’t answer, so their releases are missing here",
    );
    expect(notice).toHaveTextContent("RuTracker · login failed (403)");
    expect(notice).toHaveTextContent("Internet Archive · timed out after 20 s");
    expect(within(dialog).getByText("6 releases")).toBeInTheDocument();
    expect(within(dialog).getByText("from The Pirate Bay")).toBeInTheDocument();
    expect(within(dialog).queryByRole("button", { name: "Best match" })).toBeNull();
    // The notice comes before the results.
    expect(
      notice.compareDocumentPosition(within(dialog).getByRole("list", { name: "Releases" })),
    ).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("shows seeders as each row's largest figure, under 20 in the missing tone, in the server's order", async () => {
    stubSeason();
    stubDesktop();
    renderSeason();
    const dialog = await screen.findByRole("dialog");
    await within(dialog).findByText("6 releases");

    const seeders = within(within(dialog).getByRole("list", { name: "Releases" }))
      .getAllByRole("listitem")
      .map((row) => within(row).getByText(/^\d+$/));
    expect(seeders.map((figure) => figure.textContent)).toEqual([
      "214",
      "96",
      "31",
      "9",
      "141",
      "58",
    ]);
    expect(seeders[3]).toHaveClass("text-status-missing", "text-subsection");
    expect(seeders[0]).not.toHaveClass("text-status-missing");
    const flux = rowOf(dialog, "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX");
    expect(flux).toHaveTextContent("WEB-DL 1080p");
    expect(flux).toHaveTextContent("18.4 GB");
    expect(flux).toHaveTextContent("The Pirate Bay·7 months");
  });

  it("keeps the blocklisted release in place with Grab anyway, and only the top Grab primary", async () => {
    stubSeason();
    stubDesktop();
    renderSeason();
    const dialog = await screen.findByRole("dialog");
    await within(dialog).findByText("6 releases");

    const ethel = rowOf(dialog, "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-ETHEL");
    expect(within(ethel).getByText("Blocklisted")).toBeInTheDocument();
    expect(within(ethel).getByRole("button", { name: /^Grab anyway/ })).toBeEnabled();
    const releases = within(dialog).getByRole("list", { name: "Releases" });
    expect(within(releases).getAllByRole("listitem").indexOf(ethel)).toBe(2);
    const grabs = within(dialog).getAllByRole("button", { name: /^Grab/ });
    expect(grabs.map((button) => button.dataset.variant)).toEqual([
      "default",
      "outline",
      "outline",
      "outline",
      "outline",
      "outline",
    ]);
  });

  it.each(["phone", "desktop"])("says what a pick replaces above the results: %s", async (at) => {
    stubSeason();
    if (at === "desktop") {
      stubDesktop();
    }
    renderWithProviders(
      <ReleasePickerDialog
        target={{ kind: "season", seriesId: 1, seasonNumber: 1 }}
        subject="MobLand · season 1 packs"
        replaces="A pack you pick replaces your files."
        onClose={() => {}}
      />,
    );

    const line = await screen.findByText("A pack you pick replaces your files.");
    expect(
      line.compareDocumentPosition(screen.getByRole("list", { name: "Releases" })) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("lays each release out as a card on the phone, with a 44 px Grab", async () => {
    stubSeason();
    renderSeason();
    const dialog = await screen.findByRole("dialog", { name: "Releases" });
    expect(within(dialog).getByText("MobLand · season 1 packs")).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: "Close" })).toHaveClass("size-11");
    expect(within(dialog).queryByRole("button", { name: /^Sort/ })).toBeNull();
    await within(dialog).findByText("Best match first");

    const top = rowOf(dialog, "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX");
    expect(top).toHaveTextContent("WEB-DL 1080p·18.4 GB·7 months");
    expect(top).toHaveTextContent("214 seeders · The Pirate Bay");
    expect(within(top).getByRole("button", { name: /^Grab/ })).toHaveClass("h-11");
  });

  const FLUX = "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX";
  const ETHEL = "MobLand.S01.1080p.AMZN.WEB-DL.DDP5.1.H.264-ETHEL";

  function renderSeasonWithToasts(queryClient = testQueryClient()) {
    renderWithProviders(
      <>
        <Toaster />
        <ReleasePickerDialog
          target={{ kind: "season", seriesId: 1, seasonNumber: 1 }}
          subject="MobLand · season 1 packs"
          onClose={() => {}}
        />
      </>,
      ["/"],
      { queryClient },
    );
  }

  it("a Grab sends the grab at once and toasts it, with no dialog", async () => {
    const user = userEvent.setup();
    const grabbed = stubSeason();
    renderSeasonWithToasts();
    const picker = await screen.findByRole("dialog", { name: "Releases" });
    await within(picker).findByText(FLUX);

    await user.click(within(picker).getByRole("button", { name: `Grab ${FLUX}` }));

    await waitFor(() => expect(grabbed).toEqual([expect.objectContaining({ release_id: "flux" })]));
    expect(
      await screen.findByText(`Grabbed “${FLUX}”, follow it under Downloading on Home`),
    ).toBeInTheDocument();
    expect(screen.queryByRole("dialog", { name: /Grab/ })).toBeNull();
  });

  it("Grab anyway grabs a blocklisted release at once", async () => {
    const user = userEvent.setup();
    const grabbed = stubSeason();
    renderSeasonWithToasts();
    const picker = await screen.findByRole("dialog", { name: "Releases" });
    const ethel = listRowOf(await within(picker).findByText(ETHEL));

    await user.click(within(ethel).getByRole("button", { name: `Grab anyway ${ETHEL}` }));

    await waitFor(() =>
      expect(grabbed).toEqual([
        expect.objectContaining({ release_id: "ethel", indexer: "The Pirate Bay" }),
      ]),
    );
    expect(
      await screen.findByText(`Grabbed “${ETHEL}”, follow it under Downloading on Home`),
    ).toBeInTheDocument();
    expect(screen.queryByRole("dialog", { name: /Grab/ })).toBeNull();
    expect(within(ethel).getByText("Blocklisted")).toBeInTheDocument();
  });

  it.each(["desktop", "phone"] as const)(
    "a refused grab shows its reason under its release, with no toast, until the next grab (%s)",
    async (layout) => {
      if (layout === "desktop") stubDesktop();
      const user = userEvent.setup();
      let answers = 0;
      const grabbed = stubSeason(() => {
        answers += 1;
        return answers === 1
          ? apiError(503, "no_client", "No download client is enabled.")
          : HttpResponse.json({ external_id: "h1" });
      });
      renderSeasonWithToasts();
      const picker = await screen.findByRole("dialog", { name: "Releases" });
      const flux = listRowOf(await within(picker).findByText(FLUX));

      await user.click(within(flux).getByRole("button", { name: `Grab ${FLUX}` }));

      expect(await within(flux).findByRole("alert")).toHaveTextContent(
        "No download client is enabled.",
      );
      expect(within(picker).getAllByRole("alert")).toHaveLength(1);
      expect(grabbed).toHaveLength(1);
      expect(screen.queryByText(/Grabbed/)).toBeNull();

      await user.click(within(flux).getByRole("button", { name: `Grab ${FLUX}` }));

      expect(
        await screen.findByText(`Grabbed “${FLUX}”, follow it under Downloading on Home`),
      ).toBeInTheDocument();
      expect(within(flux).queryByRole("alert")).toBeNull();
      expect(grabbed).toHaveLength(2);
    },
  );

  it("one click sends one grab: the button is disabled while it runs", async () => {
    const user = userEvent.setup();
    let answer: () => void = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const grabbed = stubSeason(async () => {
      await answered;
      return HttpResponse.json({ external_id: "h1" });
    });
    renderSeasonWithToasts();
    const picker = await screen.findByRole("dialog", { name: "Releases" });
    const flux = listRowOf(await within(picker).findByText(FLUX));

    await user.click(within(flux).getByRole("button", { name: `Grab ${FLUX}` }));
    const running = await within(flux).findByRole("button", { name: `Grabbing… ${FLUX}` });
    expect(running).toBeDisabled();
    expect(running).toHaveTextContent("Grabbing…");
    await user.click(running);
    answer();

    expect(await within(flux).findByRole("button", { name: `Grabbed ${FLUX}` })).toBeDisabled();
    expect(grabbed).toHaveLength(1);
  });

  it("a grabbed release reads Grabbed and stays off", async () => {
    const user = userEvent.setup();
    const grabbed = stubSeason();
    renderSeasonWithToasts();
    const picker = await screen.findByRole("dialog", { name: "Releases" });
    const flux = listRowOf(await within(picker).findByText(FLUX));

    await user.click(within(flux).getByRole("button", { name: `Grab ${FLUX}` }));

    const done = await within(flux).findByRole("button", { name: `Grabbed ${FLUX}` });
    expect(done).toBeDisabled();
    expect(done).toHaveTextContent("Grabbed");
    await user.click(done);
    expect(grabbed).toHaveLength(1);
  });

  it("a release already downloading shows why and turns its button off", async () => {
    const user = userEvent.setup();
    const reason =
      "this copy is already downloading for this title; search again once it has finished or failed";
    const grabbed = stubSeason(() => apiError(409, "conflict", reason));
    renderSeasonWithToasts();
    const picker = await screen.findByRole("dialog", { name: "Releases" });
    const flux = listRowOf(await within(picker).findByText(FLUX));

    await user.click(within(flux).getByRole("button", { name: `Grab ${FLUX}` }));

    expect(await within(flux).findByRole("alert")).toHaveTextContent(reason);
    expect(within(flux).getByRole("button", { name: `Grabbed ${FLUX}` })).toBeDisabled();
    expect(grabbed).toHaveLength(1);
  });

  it("a running grab's button stays off across a re-read of the search", async () => {
    const user = userEvent.setup();
    let answer: () => void = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    const grabbed = stubSeason(async () => {
      await answered;
      return HttpResponse.json({ external_id: "h1" });
    });
    const queryClient = testQueryClient();
    renderSeasonWithToasts(queryClient);
    const picker = await screen.findByRole("dialog", { name: "Releases" });
    await user.click(
      within(listRowOf(await within(picker).findByText(FLUX))).getByRole("button", {
        name: `Grab ${FLUX}`,
      }),
    );
    await within(picker).findByRole("button", { name: `Grabbing… ${FLUX}` });

    await queryClient.refetchQueries({ queryKey: queryKeys.releasePicker.season(1, 1) });

    await waitFor(() =>
      expect(queryClient.getQueryState(queryKeys.releasePicker.season(1, 1))?.fetchStatus).toBe(
        "idle",
      ),
    );
    expect(within(picker).getByRole("button", { name: `Grabbing… ${FLUX}` })).toBeDisabled();
    answer();
    expect(await within(picker).findByRole("button", { name: `Grabbed ${FLUX}` })).toBeDisabled();
    expect(grabbed).toHaveLength(1);
  });

  it("a new search answer makes a grabbed release grabbable again", async () => {
    const user = userEvent.setup();
    stubSeason();
    const queryClient = testQueryClient();
    renderSeasonWithToasts(queryClient);
    const picker = await screen.findByRole("dialog", { name: "Releases" });
    await user.click(
      within(listRowOf(await within(picker).findByText(FLUX))).getByRole("button", {
        name: `Grab ${FLUX}`,
      }),
    );
    await within(picker).findByRole("button", { name: `Grabbed ${FLUX}` });

    await queryClient.refetchQueries({ queryKey: queryKeys.releasePicker.season(1, 1) });

    expect(await within(picker).findByRole("button", { name: `Grab ${FLUX}` })).toBeEnabled();
  });
});

describe("ReleasePicker, the movie target", () => {
  it("searches the movie by hand and grabs through its own route", async () => {
    const user = userEvent.setup();
    let searches = 0;
    let grabbed: unknown = null;
    server.use(
      http.get("/api/indexers", () => HttpResponse.json([INDEXER])),
      http.post("/api/movies/4/search", () => {
        searches += 1;
        return HttpResponse.json(
          makeReleaseSearch([
            makeReleaseView({
              release_id: "m1",
              title: "Wildwood.2025.1080p.WEB-DL",
              seeders: 44,
              size_bytes: 4_000_000_000,
              score: { components: {}, total: 72 },
            }),
          ]),
        );
      }),
      http.post("/api/movies/4/grab", async ({ request }) => {
        grabbed = await request.json();
        return HttpResponse.json({ external_id: "m-h1" }, { status: 201 });
      }),
    );

    renderWithProviders(
      <>
        <Toaster />
        <ReleasePicker target={{ kind: "movie", id: 4 }} autoSearch />
      </>,
    );
    await screen.findByText("Wildwood.2025.1080p.WEB-DL");
    expect(searches).toBe(1);
    await user.click(screen.getByRole("button", { name: "Grab Wildwood.2025.1080p.WEB-DL" }));

    await waitFor(() => expect(grabbed).not.toBeNull());
    expect(grabbed).toEqual({
      release_id: "m1",
      title: "Wildwood.2025.1080p.WEB-DL",
      download_url: "magnet:?xt=urn:btih:tv1",
      indexer: "tpb",
      score_total: 72,
      size_bytes: 4_000_000_000,
      seeders: 44,
    });
    expect(
      await screen.findByText(
        "Grabbed “Wildwood.2025.1080p.WEB-DL”, follow it under Downloading on Home",
      ),
    ).toBeInTheDocument();
  });
});
