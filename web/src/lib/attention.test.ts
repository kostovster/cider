import { describe, expect, it } from "vitest";

import type { HomeView, SittingOutSourceView } from "@/lib/api";
import {
  ATTENTION_ORDER,
  libraryLines,
  needsYou,
  sectionHealth,
  settingsHealth,
  type AttentionItem,
} from "@/lib/attention";
import { formatDayMonth } from "@/lib/format";
import { makeHomeView } from "@/test/fixtures";
import { HOME_MOCKUP_ATTENTION } from "@/test/mockups/home";

type Attention = HomeView["attention"];

function homeWith(attention: Partial<Attention>): HomeView {
  return makeHomeView({ attention: { ...makeHomeView().attention, ...attention } });
}

function rows(attention: Partial<Attention>): AttentionItem[] {
  return needsYou(homeWith(attention));
}

function only(attention: Partial<Attention>): AttentionItem {
  const [item, ...rest] = rows(attention);
  if (item === undefined || rest.length > 0) {
    throw new Error(`expected one row, got ${rest.length + (item ? 1 : 0)}`);
  }
  return item;
}

function line(item: AttentionItem): string {
  return [item.status?.word, item.detail].filter((part) => part).join(" · ");
}

const SCAN: NonNullable<Attention["scan_waiting"]> = {
  waiting_for: ["tmdb_api_key"],
  roots: [
    {
      path: "/movies",
      media_type: "movies",
      walk: { phase: "waiting", waiting_for: "tmdb_api_key" },
      done: 0,
      total: null,
    },
    {
      path: "/music",
      media_type: "music",
      walk: { phase: "scanning" },
      done: 1312,
      total: 3101,
    },
  ],
  sent_to_review: 19,
};

// A Unix time today, at the viewer's clock time.
function today(hours: number, minutes: number): number {
  const now = new Date();
  return (
    new Date(now.getFullYear(), now.getMonth(), now.getDate(), hours, minutes).getTime() / 1000
  );
}

function source(
  cause: SittingOutSourceView["cause"],
  overrides: Partial<SittingOutSourceView> = {},
): SittingOutSourceView {
  return {
    indexer_id: 2,
    name: "The Pirate Bay",
    cause,
    since: today(3, 5),
    until: today(17, 20),
    timeouts_in_a_row: 3,
    ...overrides,
  };
}

const GONE_ROOT: Attention["root_folders_unusable"][number] = {
  root_folder_id: 1,
  path: "/library/movies",
  media_type: "movies",
  state: "missing",
};

const SILENT_CLIENT: Attention["clients_not_answering"][number] = {
  client_id: 1,
  name: "qBittorrent",
  since: today(7, 56),
};

const EVERY_CONDITION: Attention = {
  ...HOME_MOCKUP_ATTENTION,
  clients_not_answering: [SILENT_CLIENT],
  root_folders_unusable: [GONE_ROOT],
  setup_gaps: ["indexer"],
  scan_waiting: SCAN,
  subtitles_not_answering: { since: today(3, 5) },
};

describe("needsYou", () => {
  it("lists the nine conditions the operator acts on, one row each, in ATTENTION_ORDER", () => {
    expect(rows(EVERY_CONDITION).map((item) => item.kind)).toEqual([
      "clients_not_answering",
      "root_folders_unusable",
      "setup_gaps",
      "scan_waiting",
      "source_sitting_out",
      "subtitles_not_answering",
      "review_pending",
      "grabs_stuck",
      "hardlinks_unavailable",
    ]);
  });

  it("leaves the backlog to the Library panel", () => {
    expect(
      rows({
        titles_got_nothing: { count: 37 },
        movies_missing: { count: 12, in_cinemas: 5, waiting_for_release: 3 },
        albums_missing: { count: 194 },
      }),
    ).toEqual([]);
  });

  it("names each row by a short summary for the phone's one row, as R4-01 draws them", () => {
    expect(
      rows({
        ...EVERY_CONDITION,
        source_sitting_out: [source("auth_refused", { name: "RuTracker" })],
        grabs_stuck: { count: 3, clients: ["slskd"], kinds: [], never_moved: false },
      }).map((item) => item.summary),
    ).toEqual([
      "qBittorrent not answering",
      "Movies folder",
      "indexer",
      "library scan",
      "RuTracker login",
      "subtitles",
      "5 folders",
      "3 stuck grabs",
      "1 root copying",
    ]);
  });

  it("says since when the subtitle models are silent, leading to their settings", () => {
    const item = only({ subtitles_not_answering: { since: today(7, 56) } });
    expect([item.title, item.status?.tone, line(item), item.action, item.to]).toEqual([
      "Subtitles",
      "failed",
      "Not answering · since 07:56",
      "Open",
      "/admin/settings/library#subtitles",
    ]);
  });

  it("gives each setup gap a row of its own, with no status, leading to where it is set", () => {
    const gaps = rows({
      setup_gaps: [
        "root_folder",
        "tmdb_api_key",
        "musicbrainz_user_agent",
        "download_client",
        "indexer",
      ],
    });
    expect(gaps.map((item) => item.status)).toEqual([null, null, null, null, null]);
    expect(
      gaps.map((item) => [item.title, item.detail, item.action, item.to, item.summary]),
    ).toEqual([
      [
        "No library folder",
        "cider has nowhere to put files",
        "Add",
        "/admin/settings/library#root-folders",
        "library folder",
      ],
      [
        "No TMDB key",
        "Movies and series are off",
        "Add TMDB key",
        "/admin/settings/plex#metadata",
        "TMDB key",
      ],
      [
        "No MusicBrainz email",
        "Music is off",
        "Add MusicBrainz email",
        "/admin/settings/plex#metadata",
        "MusicBrainz email",
      ],
      [
        "No download client",
        "Nothing can be downloaded",
        "Add",
        "/admin/settings/downloading#download-clients",
        "download client",
      ],
      ["No indexer", "Nothing can be found", "Add", "/admin/settings/sources#indexers", "indexer"],
    ]);
  });

  it("lists nothing when no condition holds", () => {
    expect(rows({})).toEqual([]);
  });

  it("gives each silent client a row of its own, leading to the download clients", () => {
    const silent = rows({
      clients_not_answering: [
        SILENT_CLIENT,
        { client_id: 3, name: "SABnzbd", since: today(-1, 42) },
      ],
    });
    const yesterday = new Date();
    yesterday.setDate(yesterday.getDate() - 1);
    expect(
      silent.map((item) => [
        item.key,
        item.title,
        item.status?.tone,
        line(item),
        item.action,
        item.to,
      ]),
    ).toEqual([
      [
        "clients_not_answering:1",
        "qBittorrent",
        "failed",
        "Not answering · since 07:56",
        "Open",
        "/admin/settings/downloading#download-clients",
      ],
      [
        "clients_not_answering:3",
        "SABnzbd",
        "failed",
        `Not answering · since ${formatDayMonth(yesterday.toISOString())} 23:42`,
        "Open",
        "/admin/settings/downloading#download-clients",
      ],
    ]);
  });

  it.each(["rate_limited", "challenged"] as const)(
    "refuses a source sitting out %s, which the server never lists",
    (cause) => {
      expect(() => rows({ source_sitting_out: [source(cause)] })).toThrow(/never served/);
    },
  );

  it("gives each sitting-out source a row of its own, in the served order", () => {
    const sources = rows({
      source_sitting_out: [
        source("timed_out", { indexer_id: 1 }),
        source("unreachable", { indexer_id: 2, name: "RuTracker" }),
      ],
    });
    expect(sources.map((item) => [item.key, item.title])).toEqual([
      ["source_sitting_out:1", "The Pirate Bay"],
      ["source_sitting_out:2", "RuTracker"],
    ]);
  });

  it.each([
    ["timed_out", "failed", "Benched · 3 timeouts in a row", "The Pirate Bay benched"],
    ["auth_refused", "failed", "Login refused · since 03:05", "The Pirate Bay login"],
    ["unreachable", "failed", "Unreachable · since 03:05", "The Pirate Bay unreachable"],
    ["malformed", "failed", "Unreadable · since 03:05", "The Pirate Bay unreadable"],
    ["failed", "failed", "Unhealthy · since 03:05", "The Pirate Bay failing"],
    ["blocked", "failed", "Not allowed · fix its URL", "The Pirate Bay address"],
  ] as const)("words a source sitting out %s by its cause", (cause, tone, second, summary) => {
    const item = only({ source_sitting_out: [source(cause)] });
    expect([item.title, item.status?.tone, line(item), item.action, item.to, item.summary]).toEqual(
      ["The Pirate Bay", tone, second, "Open", "/admin/settings/sources#indexers", summary],
    );
  });

  it("names the first folder to match and how many more", () => {
    const labels = ["Mushroom Jazz", "Home", "Liquid Spirit", "Older", "Summertape"];
    const item = only({
      review_pending: { count: 5, labels, this_scan: 0, decided_since_scan: 0 },
    });
    expect([item.title, line(item), item.action, item.to, item.summary]).toEqual([
      "5 folders need a match",
      "Mushroom Jazz and 4 more",
      "Review",
      "/admin/library/review",
      "5 folders",
    ]);
  });

  it("splits the folders to match by scan once a scan has sent some", () => {
    const item = only({
      review_pending: {
        count: 24,
        labels: ["Mushroom Jazz"],
        this_scan: 19,
        decided_since_scan: 0,
      },
    });
    expect(line(item)).toBe("5 from earlier scans · 19 from this one");
  });

  it("names one folder alone", () => {
    const item = only({
      review_pending: { count: 1, labels: ["Older"], this_scan: 0, decided_since_scan: 0 },
    });
    expect([item.title, line(item)]).toEqual(["1 folder needs a match", "Older"]);
  });

  it("shows the scanning root's progress and the setting the scan waits for", () => {
    const item = only({ scan_waiting: SCAN });
    expect(item).toEqual({
      kind: "scan_waiting",
      key: "scan_waiting",
      to: "/admin/settings/plex#metadata",
      title: "Library scan is waiting for a TMDB API key",
      status: null,
      detail: "Music is scanning, 1,312 of 3,101 folders · 19 sent to review so far",
      action: "Add TMDB key",
      summary: "library scan",
      progress: 1312 / 3101,
    });
  });

  it("draws no bar while no root is scanning", () => {
    const item = only({
      scan_waiting: {
        waiting_for: ["tmdb_api_key", "musicbrainz_user_agent"],
        roots: [],
        sent_to_review: 0,
      },
    });
    expect([item.title, item.detail, item.progress]).toEqual([
      "Library scan is waiting for a TMDB API key and a MusicBrainz contact email",
      "It goes on once that is set",
      undefined,
    ]);
  });

  it("names stuck album grabs, their client and how long nothing moved", () => {
    const item = only({
      grabs_stuck: {
        count: 3,
        clients: ["slskd"],
        kinds: ["album", "album", "album"],
        never_moved: false,
      },
    });
    expect([item.title, item.status?.tone, line(item), item.action, item.to]).toEqual([
      "3 album grabs stuck",
      "missing",
      "No progress in 3 days · slskd",
      "View",
      "/admin/downloads#downloading",
    ]);
  });

  it("says a stuck grab never moved since it was grabbed, naming every client", () => {
    const item = only({
      grabs_stuck: { count: 1, clients: ["slskd", "qBittorrent"], kinds: [], never_moved: true },
    });
    expect([item.title, line(item)]).toEqual([
      "1 grab stuck",
      "No progress since grabbed · slskd and qBittorrent",
    ]);
  });

  it("gives each root folder cider cannot use a row of its own, in red", () => {
    const folders = rows({
      root_folders_unusable: [
        GONE_ROOT,
        { root_folder_id: 2, path: "/library/tv", media_type: "tv", state: "refused" },
      ],
    });
    expect(
      folders.map((item) => [item.title, item.status?.tone, line(item), item.action, item.to]),
    ).toEqual([
      [
        "/library/movies",
        "failed",
        "Not found · Movies folder",
        "Open",
        "/admin/settings/library#root-folders",
      ],
      [
        "/library/tv",
        "failed",
        "No access · Series folder",
        "Open",
        "/admin/settings/library#root-folders",
      ],
    ]);
  });

  it("counts the roots imports copy into", () => {
    const item = only({
      hardlinks_unavailable: [
        { root_folder_id: 1, path: "/music", clients: ["qBittorrent"] },
        { root_folder_id: 2, path: "/tv", clients: ["qBittorrent"] },
      ],
    });
    expect([item.title, item.status?.tone, line(item), item.action, item.to]).toEqual([
      "Hardlinks unavailable",
      "missing",
      "Imports copy · 2 roots",
      "Open",
      "/admin/settings/library#root-folders",
    ]);
  });
});

describe("libraryLines", () => {
  it("lists the backlog as plain links: movies wanted, albums missing, grabs of 30 days", () => {
    expect(libraryLines(homeWith(EVERY_CONDITION))).toEqual([
      {
        kind: "movies_missing",
        to: "/admin/movies?lens=missing",
        lead: "12 movies wanted",
        detail: "5 in cinemas · 3 not out yet",
      },
      {
        kind: "albums_missing",
        to: "/admin/artists?lens=missing",
        lead: "194 albums missing tracks",
        detail: "cider keeps searching",
      },
      {
        kind: "titles_got_nothing",
        to: "/admin/downloads?history=failed#history",
        lead: "37 titles got nothing",
        detail: "Last 30 days",
      },
    ]);
  });

  it("says one title in the singular", () => {
    const [titles] = libraryLines(homeWith({ titles_got_nothing: { count: 1 } }));
    expect(titles?.lead).toBe("1 title got nothing");
  });

  it.each([
    [5, 3, "5 in cinemas · 3 not out yet"],
    [5, 0, "5 in cinemas"],
    [0, 3, "3 not out yet"],
    [0, 0, "cider keeps searching"],
  ])("says what of 12 wanted movies cannot be found yet (%i, %i)", (inCinemas, notOut, detail) => {
    const [movies] = libraryLines(
      homeWith({
        movies_missing: { count: 12, in_cinemas: inCinemas, waiting_for_release: notOut },
      }),
    );
    expect(movies?.detail).toBe(detail);
  });

  it("leaves out each line whose condition does not hold", () => {
    expect(libraryLines(homeWith({ ...EVERY_CONDITION, movies_missing: null }))).toHaveLength(2);
    expect(libraryLines(makeHomeView())).toEqual([]);
  });
});

describe("ATTENTION_ORDER", () => {
  it("puts what the operator acts on before the backlog", () => {
    expect(ATTENTION_ORDER).toEqual([
      "clients_not_answering",
      "root_folders_unusable",
      "setup_gaps",
      "scan_waiting",
      "source_sitting_out",
      "subtitles_not_answering",
      "review_pending",
      "grabs_stuck",
      "hardlinks_unavailable",
      "movies_missing",
      "albums_missing",
      "titles_got_nothing",
    ]);
  });
});

describe("settingsHealth", () => {
  it("is red while a source or client fails, naming both", () => {
    const home = makeHomeView({ settings_health: { failing_sources: 1, failing_clients: 2 } });
    expect(settingsHealth(home)).toBe("1 source failing, 2 download clients failing");
  });

  it("is absent while imports copy and nothing fails", () => {
    const home = homeWith({
      hardlinks_unavailable: [{ root_folder_id: 1, path: "/music", clients: ["qBittorrent"] }],
    });
    expect(settingsHealth(home)).toBeNull();
  });

  it("is absent while nothing is wrong", () => {
    expect(settingsHealth(makeHomeView())).toBeNull();
  });

  it("is absent while a root folder is gone, which marks the Library section alone", () => {
    const home = homeWith({
      root_folders_unusable: [GONE_ROOT],
      hardlinks_unavailable: [{ root_folder_id: 1, path: "/music", clients: ["qBittorrent"] }],
    });
    expect([settingsHealth(home), sectionHealth(home)]).toEqual([null, { library: "failed" }]);
  });
});
