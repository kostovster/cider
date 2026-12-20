import { SETTINGS_ROOT } from "@/routes/admin/settings/sections";

/** A navigation item of the admin shell: a sidebar item on desktop, a tab on the phone. */
export type NavSection = "home" | "movies" | "series" | "music" | "requests" | "settings";

// The phone shell has no Settings tab; the desktop sidebar has the item.
type Viewport = "desktop" | "phone";

const SECTION_PREFIXES: readonly (readonly [string, NavSection])[] = [
  ["/admin/movies", "movies"],
  ["/admin/series", "series"],
  ["/admin/artists", "music"],
  ["/admin/albums", "music"],
  ["/admin/requests", "requests"],
  [SETTINGS_ROOT, "settings"],
];

function isUnder(pathname: string, prefix: string): boolean {
  return pathname === prefix || pathname.startsWith(`${prefix}/`);
}

/**
 * The item the shell marks selected for an admin path. Every admin page outside
 * a library, Requests or Settings belongs to Home; on the phone, Settings (reached
 * from Home) belongs to Home too.
 */
export function navSectionFor(pathname: string, viewport: Viewport): NavSection {
  const section = SECTION_PREFIXES.find(([prefix]) => isUnder(pathname, prefix))?.[1] ?? "home";
  return viewport === "phone" && section === "settings" ? "home" : section;
}
