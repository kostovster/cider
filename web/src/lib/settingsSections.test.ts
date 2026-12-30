import { describe, expect, expectTypeOf, it } from "vitest";
import { Tv } from "lucide-react";

import {
  SECTION_ANCHORS,
  SETTINGS_SECTIONS,
  settingsHref,
  settingsPlaceFor,
  settingsSection,
  type GuardId,
  type SettingsSectionId,
} from "@/lib/settingsSections";

describe("SETTINGS_SECTIONS", () => {
  it("lists Account, then the seven goal sections, in nav order", () => {
    expect(SETTINGS_SECTIONS.map(({ label, path }) => [label, path])).toEqual([
      ["Account", "/admin/settings/account"],
      ["Sources", "/admin/settings/sources"],
      ["Downloading", "/admin/settings/downloading"],
      ["Library", "/admin/settings/library"],
      ["Media servers", "/admin/settings/plex"],
      ["Quality", "/admin/settings/quality"],
      ["Access", "/admin/settings/access"],
      ["Network", "/admin/settings/network"],
    ]);
  });

  it("has unique ids and paths", () => {
    const ids = SETTINGS_SECTIONS.map((s) => s.id);
    const paths = SETTINGS_SECTIONS.map((s) => s.path);
    expect(new Set(ids).size).toBe(ids.length);
    expect(new Set(paths).size).toBe(paths.length);
  });

  it("the plex section keeps id plex and path /admin/settings/plex under the label Media servers", () => {
    expect(SETTINGS_SECTIONS.find((s) => s.id === "plex")).toEqual({
      id: "plex",
      label: "Media servers",
      path: "/admin/settings/plex",
      icon: Tv,
    });
  });

  it("keeps the blocklist out of the nav", () => {
    expect(SETTINGS_SECTIONS.some((s) => s.path.endsWith("/blocklist"))).toBe(false);
  });
});

describe("settingsSection", () => {
  it("finds a section by its id", () => {
    expect(settingsSection("account").path).toBe("/admin/settings/account");
    expect(settingsSection("plex").label).toBe("Media servers");
  });
});

describe("settingsPlaceFor", () => {
  const sectionOf = (pathname: string) => {
    const place = settingsPlaceFor(pathname);
    return place.kind === "section" ? [place.section.id, place.ownPage] : place.kind;
  };

  it("maps the settings root to the index", () => {
    expect(settingsPlaceFor("/admin/settings")).toEqual({ kind: "index" });
  });

  it("maps a section's own page and the pages below it to that section", () => {
    expect(sectionOf("/admin/settings/quality")).toEqual(["quality", true]);
    expect(sectionOf("/admin/settings/access/users/3")).toEqual(["access", false]);
    expect(sectionOf("/admin/settings/account")).toEqual(["account", true]);
    expect(sectionOf("/admin/settings/account/password")).toEqual(["account", false]);
  });

  it("maps the blocklist to Downloading, off its own page", () => {
    expect(sectionOf("/admin/settings/blocklist")).toEqual(["downloading", false]);
  });

  it("does not treat a shared name prefix as a nested path", () => {
    expect(settingsPlaceFor("/admin/settings/sourcesx")).toEqual({ kind: "index" });
  });

  it("throws on a path outside settings", () => {
    expect(() => settingsPlaceFor("/admin/movies")).toThrow("Not a settings path: /admin/movies");
    expect(() => settingsPlaceFor("/admin/settings-old")).toThrow();
  });
});

describe("SECTION_ANCHORS", () => {
  it("covers every section", () => {
    expect(Object.keys(SECTION_ANCHORS).sort()).toEqual(SETTINGS_SECTIONS.map((s) => s.id).sort());
  });

  it("gives Account its four groups", () => {
    expect(SECTION_ANCHORS.account).toEqual(["profile", "appearance", "sessions", "password"]);
  });

  it("gives Media servers Plex, Jellyfin and the metadata sources, and Library the cleanup", () => {
    expect(SECTION_ANCHORS.plex).toEqual(["plex-server", "jellyfin-server", "metadata"]);
    expect(SECTION_ANCHORS.library).toEqual([
      "root-folders",
      "browse-roots",
      "library-scan",
      "subtitles",
      "cleanup",
    ]);
  });

  it("never reuses an anchor across pages", () => {
    const anchors = Object.values(SECTION_ANCHORS).flat();
    expect(new Set(anchors).size).toBe(anchors.length);
  });
});

describe("settingsHref", () => {
  it("links to a page's group by its anchor", () => {
    expect(settingsHref("account", "password")).toBe("/admin/settings/account#password");
    expect(settingsHref("sources", "indexers")).toBe("/admin/settings/sources#indexers");
    expect(settingsHref("downloading", "after-download")).toBe(
      "/admin/settings/downloading#after-download",
    );
    expect(settingsHref("library", "root-folders")).toBe("/admin/settings/library#root-folders");
    expect(settingsHref("plex", "metadata")).toBe("/admin/settings/plex#metadata");
    expect(settingsHref("quality", "metadata-profiles")).toBe(
      "/admin/settings/quality#metadata-profiles",
    );
    expect(settingsHref("access", "users")).toBe("/admin/settings/access#users");
    expect(settingsHref("network", "diagnostics")).toBe("/admin/settings/network#diagnostics");
  });

  it("takes only an anchor of the page it names", () => {
    expectTypeOf<"metadata">().toExtend<Parameters<typeof settingsHref<"plex">>[1]>();
    expectTypeOf<"metadata">().not.toExtend<Parameters<typeof settingsHref<"sources">>[1]>();
    expectTypeOf<"cleanup">().not.toExtend<Parameters<typeof settingsHref<"plex">>[1]>();
  });
});

describe("GuardId", () => {
  it("admits a page with one of its own anchors, and the wizard with any anchor", () => {
    expectTypeOf<"plex.metadata">().toExtend<GuardId>();
    expectTypeOf<"library.cleanup">().toExtend<GuardId>();
    expectTypeOf<"account.sessions">().toExtend<GuardId>();
    expectTypeOf<"wizard.plex-server">().toExtend<GuardId>();
  });

  it("refuses an anchor of another page, an unknown page and an unknown anchor", () => {
    expectTypeOf<"sources.cleanup">().not.toExtend<GuardId>();
    expectTypeOf<"overview.indexers">().not.toExtend<GuardId>();
    expectTypeOf<"wizard.welcome">().not.toExtend<GuardId>();
    expectTypeOf<`${SettingsSectionId}.profile`>().not.toExtend<GuardId>();
  });
});
