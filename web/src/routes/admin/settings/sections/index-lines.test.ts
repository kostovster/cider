import { describe, expect, it } from "vitest";

import type {
  AttentionView,
  DownloadClientView,
  IndexerView,
  SourceCauseView,
  UserView,
} from "@/lib/api";
import { NO_INDEXER_USE, ROOT_FOLDER, makeJellyfinSettings, makeUserView } from "@/test/fixtures";
import {
  accessLines,
  downloadingLines,
  libraryLines,
  mediaServerLines,
  networkLines,
  qualityLines,
  sourcesLines,
  type HealthLine,
  type SectionLines,
} from "@/routes/admin/settings/sections/index-lines";

const TB = 1_000_000_000_000;

type Plain = { lead?: [string, string]; facts: readonly string[] };

function plain(line: HealthLine): Plain {
  return line.lead
    ? { lead: [line.lead.tone, line.lead.word], facts: line.facts }
    : { facts: line.facts };
}

function both(lines: SectionLines): { desktop: Plain; phone: Plain } {
  return { desktop: plain(lines.desktop), phone: plain(lines.phone) };
}

function indexer(overrides: Partial<IndexerView>): IndexerView {
  return {
    ...NO_INDEXER_USE,
    id: 1,
    name: "The Pirate Bay",
    kind: "the_pirate_bay",
    url: "https://thepiratebay.org",
    auth_kind: "none",
    categories: [],
    enabled: true,
    has_secret: false,
    priority: 25,
    created_at: 1,
    health: "healthy",
    ...overrides,
  };
}

function client(overrides: Partial<DownloadClientView>): DownloadClientView {
  return {
    id: 1,
    name: "qBittorrent",
    kind: "qbittorrent",
    url: "http://localhost:8082",
    auth_kind: "password",
    has_password: true,
    enabled: true,
    path_mappings: [],
    created_at: 1,
    health: "healthy",
    unread_since: null,
    indexer_id: null,
    ...overrides,
  };
}

const NOW = new Date(2026, 10, 22, 12, 0).getTime();
const at = (hours: number, minutes: number) =>
  new Date(2026, 10, 22, hours, minutes).getTime() / 1000;

function sitOut(cause: SourceCauseView): NonNullable<IndexerView["sit_out"]> {
  return {
    cause,
    since: at(9, 40),
    until: at(17, 20),
    strikes: 1,
    detail: "indexer unreachable",
    timeouts_in_a_row: 3,
  };
}

describe("sourcesLines", () => {
  const healthy = [indexer({ id: 2 }), indexer({ id: 3, name: "Internet Archive" })];
  const sittingOut = (cause: SourceCauseView, overrides: Partial<IndexerView> = {}) => [
    indexer({
      id: 1,
      name: "RuTracker",
      health: "unhealthy",
      sit_out: sitOut(cause),
      ...overrides,
    }),
    ...healthy,
  ];

  it("counts a source with no run healthy", () => {
    expect(both(sourcesLines(healthy, NOW))).toEqual({
      desktop: { facts: ["2 healthy"] },
      phone: { facts: ["2 healthy"] },
    });
  });

  it("names a source its site slows down as a fact, never healthy", () => {
    expect(
      plain(sourcesLines(sittingOut("rate_limited", { health: "healthy" }), NOW).desktop),
    ).toEqual({
      facts: ["2 healthy", "RuTracker slowed down by the site until 17:20"],
    });
  });

  it("leads with a benched source in red", () => {
    expect(both(sourcesLines(sittingOut("timed_out"), NOW))).toEqual({
      desktop: { lead: ["failed", "RuTracker benched"], facts: ["2 healthy"] },
      phone: { lead: ["failed", "RuTracker benched"], facts: ["2 healthy"] },
    });
  });

  it("names a parked source as a fact, never a failing one", () => {
    expect(plain(sourcesLines(sittingOut("challenged"), NOW).desktop)).toEqual({
      facts: ["2 healthy", "RuTracker parked: blocked by the site's bot protection"],
    });
  });

  it.each(["auth_refused", "unreachable", "malformed", "failed", "blocked"] as const)(
    "leads with a source sitting out %s in red as failing",
    (cause) => {
      expect(plain(sourcesLines(sittingOut(cause), NOW).desktop)).toEqual({
        lead: ["failed", "RuTracker failing"],
        facts: ["2 healthy"],
      });
    },
  );

  it("counts a disabled source with a run nowhere", () => {
    expect(plain(sourcesLines(sittingOut("unreachable", { enabled: false }), NOW).desktop)).toEqual(
      { facts: ["2 healthy"] },
    );
  });

  it("says failing once any failing source is not benched", () => {
    const indexers = [
      ...sittingOut("timed_out"),
      indexer({ id: 4, name: "NZBgeek", sit_out: sitOut("unreachable") }),
    ];
    expect(plain(sourcesLines(indexers, NOW).desktop)).toEqual({
      lead: ["failed", "RuTracker and NZBgeek failing"],
      facts: ["2 healthy"],
    });
  });

  it("asks for an indexer when none is enabled", () => {
    expect(plain(sourcesLines([indexer({ enabled: false })], NOW).phone)).toEqual({
      lead: ["missing", "No indexer enabled"],
      facts: [],
    });
  });
});

describe("downloadingLines", () => {
  const clients = [client({}), client({ id: 2, name: "slskd", kind: "soulseek" })];

  it("names the healthy clients from lg and counts them below it", () => {
    expect(both(downloadingLines({ clients, blocked: 193 }))).toEqual({
      desktop: { facts: ["qBittorrent and slskd healthy", "193 blocked releases"] },
      phone: { facts: ["2 clients healthy", "193 blocked"] },
    });
  });

  it("leads with a failing client in red", () => {
    const failing = [client({}), client({ id: 2, name: "slskd", health: "unhealthy" })];
    expect(both(downloadingLines({ clients: failing, blocked: 1 }))).toEqual({
      desktop: {
        lead: ["failed", "slskd failing"],
        facts: ["qBittorrent healthy", "1 blocked release"],
      },
      phone: { lead: ["failed", "slskd failing"], facts: ["1 client healthy", "1 blocked"] },
    });
  });

  const silent = { health: "unhealthy", unread_since: at(7, 56) } as const;
  it.each([
    ["one silent client", [silent, {}], ["failed", "qBittorrent not answering"], ["slskd healthy"]],
    ["two silent clients", [silent, silent], ["failed", "qBittorrent and slskd not answering"], []],
    [
      "a silent client and one with a fault",
      [silent, { health: "unhealthy" }],
      ["failed", "qBittorrent and slskd failing"],
      [],
    ],
    [
      "a silent client that is switched off",
      [{ ...silent, enabled: false }, {}],
      undefined,
      ["slskd healthy"],
    ],
    ["a client not read yet", [{ health: null }, {}], undefined, ["slskd healthy"]],
  ] as const)("reads %s", (_case, [first, second], lead, facts) => {
    const shown = [client(first), client({ id: 2, name: "slskd", ...second })];
    expect(plain(downloadingLines({ clients: shown, blocked: 0 }).desktop)).toEqual(
      lead === undefined ? { facts } : { lead, facts },
    );
  });

  it("leaves out an empty blocklist", () => {
    expect(plain(downloadingLines({ clients, blocked: 0 }).desktop)).toEqual({
      facts: ["qBittorrent and slskd healthy"],
    });
  });

  it("asks for a download client when none is enabled", () => {
    expect(
      plain(downloadingLines({ clients: [client({ enabled: false })], blocked: 4 }).desktop),
    ).toEqual({
      lead: ["missing", "No download client enabled"],
      facts: [],
    });
  });
});

describe("libraryLines", () => {
  const roots = [1, 2, 3].map((id) => ({ ...ROOT_FOLDER, id, path: `/data/${id}` }));
  const copying = (...ids: number[]): AttentionView["hardlinks_unavailable"] =>
    ids.map((id) => ({ root_folder_id: id, path: `/data/${id}`, clients: ["qBittorrent"] }));

  it("names the roots imports copy into in the missing tone, and the free space from lg", () => {
    expect(both(libraryLines({ unavailable: copying(3), roots, freeBytes: 11.3 * TB }))).toEqual({
      desktop: {
        lead: ["missing", "Hardlinks unavailable on 1 of 3 roots"],
        facts: ["11.3 TB free"],
      },
      phone: { lead: ["missing", "Hardlinks unavailable on 1 root"], facts: [] },
    });
  });

  it("counts the root folders when every import hardlinks", () => {
    expect(both(libraryLines({ unavailable: [], roots, freeBytes: 11.3 * TB }))).toEqual({
      desktop: { facts: ["3 root folders", "11.3 TB free"] },
      phone: { facts: ["3 root folders"] },
    });
  });

  it("counts only the listed roots imports copy into", () => {
    expect(
      plain(libraryLines({ unavailable: copying(3, 9), roots, freeBytes: 11.3 * TB }).desktop),
    ).toEqual({
      lead: ["missing", "Hardlinks unavailable on 1 of 3 roots"],
      facts: ["11.3 TB free"],
    });
    expect(
      plain(libraryLines({ unavailable: copying(9), roots, freeBytes: 11.3 * TB }).desktop),
    ).toEqual({ facts: ["3 root folders", "11.3 TB free"] });
  });

  it.each([
    [["missing", "ready", "ready"], "Movies folder not found"],
    [["ready", "refused", "ready"], "No access to the Series folder"],
    [["missing", "missing", "ready"], "2 root folders not found"],
    [["missing", "refused", "ready"], "2 root folders need you"],
  ] as const)("leads in red with the root folders cider cannot use (%j)", (states, lead) => {
    const media = ["movies", "tv", "music"] as const;
    const read = states.map((state, i) => ({
      ...ROOT_FOLDER,
      id: i + 1,
      media_type: media[i] ?? "movies",
      state,
    }));
    expect(
      both(libraryLines({ unavailable: copying(3), roots: read, freeBytes: 11.3 * TB })),
    ).toEqual({
      desktop: { lead: ["failed", lead], facts: ["3 root folders", "11.3 TB free"] },
      phone: { lead: ["failed", lead], facts: ["3 root folders"] },
    });
  });

  it("asks for a root folder when there is none", () => {
    expect(
      plain(libraryLines({ unavailable: copying(9), roots: [], freeBytes: 0 }).desktop),
    ).toEqual({
      lead: ["missing", "No root folder"],
      facts: [],
    });
  });
});

describe("mediaServerLines", () => {
  const metadata = {
    has_tmdb_api_key: true,
    musicbrainz_user_agent: "cider (owner@example.com)",
    tmdb_region: "US",
  };
  const plex = { url: "http://192.0.2.10:32400", has_token: true, genres_and_covers: false };

  it("names the connected servers and the metadata sources", () => {
    expect(
      plain(mediaServerLines({ plex, jellyfin: makeJellyfinSettings(), metadata }).desktop),
    ).toEqual({ facts: ["Plex connected", "TMDB and MusicBrainz"] });
  });

  it("names both servers, and says when none is connected", () => {
    const jellyfin = makeJellyfinSettings({ url: "http://192.0.2.11:8096", has_api_key: true });
    expect(plain(mediaServerLines({ plex, jellyfin, metadata }).phone).facts[0]).toBe(
      "Plex and Jellyfin connected",
    );
    expect(
      plain(
        mediaServerLines({
          plex: { has_token: false, genres_and_covers: false },
          jellyfin: makeJellyfinSettings(),
          metadata,
        }).phone,
      ).facts[0],
    ).toBe("No media server");
  });

  it("asks for a metadata source when none is set up", () => {
    const none = { has_tmdb_api_key: false, musicbrainz_user_agent: null, tmdb_region: "US" };
    expect(
      plain(mediaServerLines({ plex, jellyfin: makeJellyfinSettings(), metadata: none }).desktop),
    ).toEqual({
      lead: ["missing", "No metadata source"],
      facts: ["Plex connected"],
    });
  });
});

describe("qualityLines", () => {
  it("counts the profiles and album types from lg and the profiles below it", () => {
    expect(both(qualityLines({ qualityProfiles: 4, metadataProfiles: 1 }))).toEqual({
      desktop: { facts: ["4 profiles", "1 album type"] },
      phone: { facts: ["4 profiles"] },
    });
  });
});

describe("accessLines", () => {
  const user = (overrides: Partial<UserView>): UserView =>
    makeUserView({ id: 1, username: "owner", role: "admin", ...overrides });

  it("counts the users and the household members on auto-approve", () => {
    const users = [
      user({ auto_approve: true }),
      user({ id: 2, username: "service", api_key_count: 1 }),
      user({ id: 3, username: "alex", role: "user", auto_approve: true }),
      user({ id: 4, username: "sam", role: "user", auto_approve: true }),
      user({ id: 5, username: "kim", role: "user", auto_approve: true }),
    ];
    expect(plain(accessLines(users).desktop)).toEqual({ facts: ["5 users", "3 on auto-approve"] });
  });

  it("counts only household members on auto-approve, not a user-role service account", () => {
    const users = [
      user({ id: 3, username: "alex", role: "user", auto_approve: true }),
      user({
        id: 6,
        username: "apikey-user",
        role: "user",
        service_account: true,
        auto_approve: true,
      }),
    ];
    expect(plain(accessLines(users).desktop)).toEqual({ facts: ["2 users", "1 on auto-approve"] });
  });

  it("leaves out auto-approve when no household member has it", () => {
    expect(plain(accessLines([user({})]).phone)).toEqual({ facts: ["1 user"] });
  });
});

describe("networkLines", () => {
  it("says whether local-network addresses are allowed", () => {
    expect(plain(networkLines(true).desktop).facts).toEqual(["Local-network addresses allowed"]);
    expect(plain(networkLines(false).phone).facts).toEqual(["Local-network addresses blocked"]);
  });
});
