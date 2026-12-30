import { describe, expect, expectTypeOf, it } from "vitest";
import { screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse, ws } from "msw";

import { App } from "@/App";
import { SETTINGS_REGISTRY, searchSettings, type SettingsEntry } from "@/lib/settingsRegistry";
import { SECTION_ANCHORS, settingsHref } from "@/lib/settingsSections";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { server } from "@/test/server";
import { renderWithProviders } from "@/test/render";
import { makeIdentity } from "@/test/fixtures";

const ids = (entries: SettingsEntry[]) => entries.map((e) => e.id);

const queueSocket = ws.link(/\/ws$/);

describe("settings registry", () => {
  it("gives every entry a unique id", () => {
    const all = SETTINGS_REGISTRY.map((e) => e.id);
    expect(new Set(all).size).toBe(all.length);
  });

  it("points every entry at an anchor its page owns", () => {
    for (const entry of SETTINGS_REGISTRY) {
      expect(SECTION_ANCHORS[entry.page], entry.id).toContain(entry.anchor);
    }
  });

  it("lists every anchor of the frozen vocabulary", () => {
    const listed = new Set(SETTINGS_REGISTRY.map((e) => `${e.page}.${e.anchor}`));
    const vocabulary = Object.entries(SECTION_ANCHORS).flatMap(([page, anchors]) =>
      anchors.map((anchor) => `${page}.${anchor}`),
    );
    expect(vocabulary.filter((id) => !listed.has(id))).toEqual([]);
  });

  it("refuses a settings group whose anchor is not registered, at compile time", () => {
    const group = (
      // @ts-expect-error "nowhere" is not a registered settings anchor.
      <SettingsGroup anchor="nowhere" title="Nowhere">
        body
      </SettingsGroup>
    );
    expect(group.props).toHaveProperty("anchor", "nowhere");
  });

  it("refuses an entry naming another page's anchor, at compile time", () => {
    type Entry<P, A> = { id: string; label: string; page: P; anchor: A; keywords: string[] };
    expectTypeOf<Entry<"plex", "metadata">>().toExtend<SettingsEntry>();
    expectTypeOf<Entry<"sources", "metadata">>().not.toExtend<SettingsEntry>();
  });

  it("links an entry to its page and group anchor", () => {
    const byId = (id: string) => SETTINGS_REGISTRY.find((e) => e.id === id) as SettingsEntry;
    const hrefOf = (id: string) => {
      const entry = byId(id);
      return settingsHref(entry.page, entry.anchor);
    };
    expect(hrefOf("downloading.unmonitor-at-cutoff")).toBe(
      "/admin/settings/downloading#after-download",
    );
    expect(hrefOf("account.password")).toBe("/admin/settings/account#password");
    expect(hrefOf("plex.jellyfin-server")).toBe("/admin/settings/plex#jellyfin-server");
    expect(hrefOf("plex.jellyfin-api-key")).toBe("/admin/settings/plex#jellyfin-server");
  });
});

describe("searchSettings", () => {
  it("ranks a label prefix, then a word prefix, then a substring, then a keyword or page match", () => {
    expect(ids(searchSettings("pro"))).toEqual([
      "account.profile",
      "quality.quality-profiles",
      "access.auto-approve",
      "sources.indexers",
      "plex.metadata",
      "quality.metadata-profiles",
    ]);
  });

  it("names the album types so, and still finds them as metadata profiles", () => {
    expect(SETTINGS_REGISTRY.find((e) => e.id === "quality.metadata-profiles")?.label).toBe(
      "Album types",
    );
    expect(ids(searchSettings("album types"))).toEqual(["quality.metadata-profiles"]);
    expect(ids(searchSettings("metadata profile"))).toEqual(["quality.metadata-profiles"]);
  });

  it("matches keywords and the page label, ignoring case", () => {
    expect(ids(searchSettings("QBITTORRENT"))).toEqual([
      "downloading.download-clients",
      "downloading.add-download-client",
    ]);
    expect(ids(searchSettings("MEDIA SERVERS"))).toEqual([
      "plex.plex-server",
      "plex.plex-token",
      "plex.plex-sections",
      "plex.plex-genres-covers",
      "plex.jellyfin-server",
      "plex.jellyfin-api-key",
      "plex.metadata",
      "plex.tmdb-key",
      "plex.region",
      "plex.musicbrainz-contact",
    ]);
  });

  it("names After download's settings in round 5's words, finding them by the old ones", () => {
    const labels = (query: string) => searchSettings(query).map((entry) => entry.label);
    expect(labels("unmonitor")).toEqual([
      "Stop searching once upgrades are done",
      "Apply to titles already done",
    ]);
    expect(labels("cutoff")).toEqual(expect.arrayContaining(labels("unmonitor")));
    expect(ids(searchSettings("advanced"))).toContain("network.diagnostics");
    expect(ids(searchSettings("remote path"))).toEqual(["downloading.path-mappings"]);
  });

  it.each(["tidy", "rename songs", "music folders", "organise", "album folder"])(
    "finds the tidy-up of the music folders by %j",
    (query) => {
      expect(ids(searchSettings(query))).toContain("library.tidy-music-folders");
    },
  );

  it.each(["tags", "metadata", "artist", "musicbrainz", "plex", "names", "id3"])(
    "finds the names in songs by %j among the six the palette lists",
    (query) => {
      expect(ids(searchSettings(query, 6))).toContain("library.names-in-songs");
    },
  );

  it.each([
    ["subtitles", "library.subtitles"],
    ["translation", "library.subtitles"],
    ["whisper", "library.subtitles"],
    ["ffmpeg", "library.subtitles"],
    ["subtitle api key", "library.subtitles-models"],
    ["llm", "library.subtitles-models"],
  ])("finds the subtitles by %j", (query, id) => {
    expect(ids(searchSettings(query, 6))).toContain(id);
  });

  it("matches the words in any order, whatever the punctuation of either side", () => {
    expect(ids(searchSettings("signing secret api key"))).toEqual(["network.api-key-secret"]);
    expect(ids(searchSettings("auto approve"))).toEqual(["access.auto-approve"]);
    expect(ids(searchSettings("key tmdb"))).toEqual(["plex.tmdb-key"]);
  });

  it("caps the result count", () => {
    expect(ids(searchSettings("pro", 2))).toEqual(["account.profile", "quality.quality-profiles"]);
  });

  it.each(["", "p", "  p  "])("returns nothing for the short query %j", (query) => {
    expect(searchSettings(query)).toEqual([]);
  });

  it("returns nothing when no setting matches", () => {
    expect(searchSettings("zzz")).toEqual([]);
  });
});

describe("every registry entry lands on its group", () => {
  it.each(SETTINGS_REGISTRY.map((entry) => [entry.id, entry] as const))(
    "%s",
    async (_id, entry) => {
      server.use(
        http.get("/api/me", () => HttpResponse.json(makeIdentity())),
        // The group is mounted whatever its data; the page's reads fail at once, so
        // the page settles and the reveal does not wait out its deadline.
        http.get("/api/*", () => HttpResponse.json({}, { status: 500 })),
        queueSocket.addEventListener("connection", () => {}),
      );

      renderWithProviders(<App />, [settingsHref(entry.page, entry.anchor)]);

      const target = await waitFor(() => {
        const el = document.getElementById(entry.anchor);
        expect(el).not.toBeNull();
        return el as HTMLElement;
      });
      expect(target.tagName).toBe("SECTION");
      await waitFor(() => expect(target).toHaveFocus());
      expect(target).toBeVisible();
      // An advanced group opens itself on its own hash.
      expect(
        within(target).queryByRole("button", { name: "Advanced", expanded: false }),
      ).not.toBeInTheDocument();
      expect(screen.queryByText("That setting isn't on this page")).not.toBeInTheDocument();
    },
  );
});
