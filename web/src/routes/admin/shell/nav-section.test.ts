import { describe, expect, it } from "vitest";

import { navSectionFor, type NavSection } from "@/routes/admin/shell/nav-section";

// Every admin route the app serves, with the item selected on desktop and on the phone;
// `/admin/upcoming` redirects to Home.
const ROUTES: readonly (readonly [string, NavSection, NavSection])[] = [
  ["/admin", "home", "home"],
  ["/admin/library/review", "home", "home"],
  ["/admin/downloads", "home", "home"],
  ["/admin/movies", "movies", "movies"],
  ["/admin/movies/12", "movies", "movies"],
  ["/admin/series", "series", "series"],
  ["/admin/series/7", "series", "series"],
  ["/admin/artists", "music", "music"],
  ["/admin/artists/3", "music", "music"],
  ["/admin/albums/41", "music", "music"],
  ["/admin/requests", "requests", "requests"],
  ["/admin/upcoming", "home", "home"],
  ["/admin/settings", "settings", "home"],
  ["/admin/settings/sources", "settings", "home"],
  ["/admin/settings/downloading", "settings", "home"],
  ["/admin/settings/library", "settings", "home"],
  ["/admin/settings/plex", "settings", "home"],
  ["/admin/settings/quality", "settings", "home"],
  ["/admin/settings/access", "settings", "home"],
  ["/admin/settings/network", "settings", "home"],
  ["/admin/settings/blocklist", "settings", "home"],
];

describe("navSectionFor", () => {
  it.each(ROUTES)("selects %s as %s on desktop and %s on the phone", (path, desktop, phone) => {
    expect(navSectionFor(path, "desktop")).toBe(desktop);
    expect(navSectionFor(path, "phone")).toBe(phone);
  });

  it("matches a section on a path-segment boundary", () => {
    expect(navSectionFor("/admin/moviesque", "desktop")).toBe("home");
    expect(navSectionFor("/admin/settingsx", "desktop")).toBe("home");
  });
});
