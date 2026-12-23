import { describe, expect, it } from "vitest";

import type {
  DownloadClientView,
  IndexerView,
  SkippedSourceView,
  SourceCauseView,
} from "@/lib/api";
import { DOWNLOAD_CLIENT_KIND_VALUES } from "@/components/blocks/connection-editor-schema";
import {
  CLIENT_PROTOCOLS,
  clientFacts,
  clientSince,
  hostOf,
  indexerUsage,
  isSoulseek,
  isBenched,
  isUnhealthy,
  sitOutLine,
  sitOutReason,
  sitOutStanding,
  skippedReason,
} from "@/lib/connections";
import { NO_INDEXER_USE } from "@/test/fixtures";

const NOW = new Date(2026, 10, 11, 12, 0).getTime();
const nowSecs = (minutesAgo: number) => Math.floor(NOW / 1000) - minutesAgo * 60;

const INDEXER: IndexerView = {
  ...NO_INDEXER_USE,
  id: 1,
  name: "The Pirate Bay",
  kind: "the_pirate_bay",
  url: "https://tpb.example",
  auth_kind: "none",
  categories: [],
  enabled: true,
  has_secret: false,
  priority: 25,
  created_at: 1,
};

const CLIENT: DownloadClientView = {
  id: 1,
  name: "qBittorrent",
  kind: "qbittorrent",
  url: "http://localhost:8082/",
  auth_kind: "subnet",
  has_password: false,
  enabled: true,
  path_mappings: [],
  created_at: 1,
  unread_since: null,
  indexer_id: null,
};

describe("hostOf", () => {
  it("keeps the host and port, and returns a URL that does not parse as is", () => {
    expect([hostOf("http://127.0.0.1:5030/api"), hostOf("not a url")]).toEqual([
      "127.0.0.1:5030",
      "not a url",
    ]);
  });
});

describe("indexerUsage", () => {
  it("leads with the imports and the search time, rounded to whole seconds", () => {
    expect(indexerUsage({ ...INDEXER, imported_count: 186, avg_search_ms: 23_600 }, NOW)).toBe(
      "186 imported · about 24 s a search",
    );
  });

  it("says the imports alone when no search answered, and a fast search as about 1 s", () => {
    expect([
      indexerUsage({ ...INDEXER, imported_count: 942 }, NOW),
      indexerUsage({ ...INDEXER, imported_count: 1_204, avg_search_ms: 120 }, NOW),
    ]).toEqual(["942 imported", "1,204 imported · about 1 s a search"]);
  });

  it("says when it was last searched while nothing was imported from it", () => {
    expect([
      indexerUsage({ ...INDEXER, last_search_at: nowSecs(12), avg_search_ms: 900 }, NOW),
      indexerUsage(INDEXER, NOW),
    ]).toEqual(["Last search 12 min ago", "Not searched yet"]);
  });
});

const at = (day: number, hours: number, minutes: number) =>
  Math.floor(new Date(2026, 10, day, hours, minutes).getTime() / 1000);

function sitOut(
  cause: SourceCauseView,
  overrides: Partial<NonNullable<IndexerView["sit_out"]>> = {},
): NonNullable<IndexerView["sit_out"]> {
  return {
    cause,
    since: at(11, 9, 40),
    until: at(11, 17, 20),
    strikes: 1,
    detail: "indexer unreachable: connection refused",
    timeouts_in_a_row: 3,
    ...overrides,
  };
}

describe("the sit-out lines", () => {
  const RUN = sitOut("unreachable", { since: at(11, 14, 5), until: at(11, 14, 20) });
  const checks = "Since 14:05 · cider checks it again at 14:20";
  const rows = [
    ["rate_limited", sitOut("rate_limited"), "Slowed down by the site until 17:20", null],
    [
      "timed_out",
      sitOut("timed_out", { until: at(11, 17, 20) }),
      "Since 09:40 · 186 imported",
      {
        text: "Benched after 3 timeouts in a row; cider searches it again at 17:20, or a test search readmits it now",
        tone: "failed",
      },
    ],
    [
      "challenged",
      sitOut("challenged", { since: at(9, 22, 5), until: at(11, 21, 40) }),
      "Since 9 Nov · cider checks it again at 21:40",
      { text: "Blocked by the site's bot protection; cider never works around it", tone: "off" },
    ],
    [
      "auth_refused",
      { ...RUN, cause: "auth_refused", detail: "indexer auth failed: wrong password" },
      checks,
      { text: "indexer auth failed: wrong password", tone: "failed" },
    ],
    ["unreachable", RUN, checks, { text: RUN.detail, tone: "failed" }],
    [
      "malformed",
      { ...RUN, cause: "malformed", detail: "indexer parse error" },
      checks,
      { text: "indexer parse error", tone: "failed" },
    ],
    [
      "failed",
      { ...RUN, cause: "failed", detail: "indexer error: 100" },
      checks,
      { text: "indexer error: 100", tone: "failed" },
    ],
    [
      "blocked",
      { ...RUN, cause: "blocked", detail: "the URL is on a local network" },
      "Since 14:05 · fix its URL or turn on Allow local-network addresses in Settings › Network",
      { text: "the URL is on a local network", tone: "failed" },
    ],
  ] as const;

  it.each(rows)("word a %s run's state line and reason", (_cause, run, line, reason) => {
    expect([
      sitOutLine({ auth_kind: "api_key", imported_count: 186 }, run, NOW),
      sitOutReason(run, NOW),
    ]).toEqual([line, reason]);
  });

  it("say when cider tries a refused form login again", () => {
    expect(
      sitOutLine(
        { auth_kind: "form_login", imported_count: 0 },
        sitOut("auth_refused", { since: at(11, 14, 5), until: at(11, 20, 5) }),
        NOW,
      ),
    ).toBe("Since 14:05 · cider tries its login again at 20:05");
  });

  it("carry a time not today with its day", () => {
    expect(sitOutLine(INDEXER, sitOut("rate_limited", { until: at(12, 3, 5) }), NOW)).toBe(
      "Slowed down by the site until 12 Nov 03:05",
    );
  });
});

describe("isBenched", () => {
  it("is an enabled indexer sitting out a run of timeouts, and nothing else", () => {
    expect([
      isBenched({ ...INDEXER, sit_out: sitOut("timed_out") }),
      isBenched({ ...INDEXER, enabled: false, sit_out: sitOut("timed_out") }),
      isBenched({ ...INDEXER, sit_out: sitOut("unreachable") }),
      isBenched(INDEXER),
    ]).toEqual([true, false, false, false]);
  });
});

describe("sitOutStanding", () => {
  it.each([
    ["rate_limited", { fact: "RuTracker slowed down by the site until 17:20" }],
    ["timed_out", { lead: "benched" }],
    ["challenged", { fact: "RuTracker parked: blocked by the site's bot protection" }],
    ["auth_refused", { lead: "failing" }],
    ["unreachable", { lead: "failing" }],
    ["malformed", { lead: "failing" }],
    ["failed", { lead: "failing" }],
    ["blocked", { lead: "failing" }],
  ] as const)("names a %s run on the settings index", (cause, standing) => {
    expect(sitOutStanding("RuTracker", sitOut(cause), NOW)).toEqual(standing);
  });
});

describe("clientFacts", () => {
  it("names the path mappings, then since when the client is silent", () => {
    expect(
      clientFacts(
        {
          ...CLIENT,
          path_mappings: [{ remote: "/downloads", local: "/library/downloads" }],
          unread_since: nowSecs(4 * 60 + 4),
        },
        NOW,
      ),
    ).toEqual(["1 path mapping", "since 07:56"]);
  });

  it("leaves out what the client does not have, and when it was last checked", () => {
    expect(clientFacts({ ...CLIENT, last_health_check_at: nowSecs(2) }, NOW)).toEqual([]);
  });
});

describe("clientSince", () => {
  it.each([
    ["today", { unread_since: nowSecs(4 * 60 + 4) }, "since 07:56"],
    ["another day", { unread_since: nowSecs(12 * 60 + 18) }, "since 10 Nov 23:42"],
    ["while it answers", { unread_since: null }, null],
    ["while it is switched off", { enabled: false, unread_since: nowSecs(5) }, null],
  ] as const)("says since when a client is silent: %s", (_case, client, expected) => {
    expect(clientSince({ ...CLIENT, ...client }, NOW)).toBe(expected);
  });
});

describe("the protocols", () => {
  it("offer every download-client kind exactly once", () => {
    const kinds = CLIENT_PROTOCOLS.flatMap((protocol) => protocol.clients.map((c) => c.kind));
    expect([...kinds].sort()).toEqual([...DOWNLOAD_CLIENT_KIND_VALUES].sort());
  });

  it("list the slskd indexers apart", () => {
    expect([isSoulseek(INDEXER), isSoulseek({ ...INDEXER, kind: "soulseek" })]).toEqual([
      false,
      true,
    ]);
  });

  it("call only a connection whose check failed unhealthy", () => {
    expect(
      [{ health: "unhealthy" }, { health: "healthy" }, { health: null }, {}].map(isUnhealthy),
    ).toEqual([true, false, false, false]);
  });
});

describe("skippedReason", () => {
  it("says why each source sat out a search", () => {
    const until = Math.floor(NOW / 1000) + 5 * 3600;
    const reason = (cause: SkippedSourceView["cause"]) =>
      skippedReason({ indexer: "X", cause, until }, NOW);
    expect(
      (
        [
          "rate_limited",
          "timed_out",
          "auth_refused",
          "unreachable",
          "malformed",
          "failed",
          "blocked",
        ] as const
      ).map(reason),
    ).toEqual([
      "slowed down by the site until 17:00",
      "benched until 17:00",
      "refuses cider's login",
      "can't be reached",
      "answers in a way cider can't read",
      "failing",
      "address isn't allowed",
    ]);
  });
});
