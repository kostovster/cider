import type { TitleKind } from "@/lib/titlePath";
import type { components } from "@/types/api.gen";

export type PlexLinkView = components["schemas"]["PlexLinkView"];
export type PlexListing = Extract<PlexLinkView, { kind: "listed" }>;

/** What the button that opens a title in Plex says. */
export const OPEN_IN_PLEX = {
  movie: "Watch in Plex",
  series: "Watch in Plex",
  artist: "Listen in Plex",
  album: "Listen in Plex",
} as const satisfies Record<TitleKind, string>;

type Browser = Pick<Navigator, "userAgent" | "maxTouchPoints">;

// An iPad's browser says it is a Mac, and no Mac has a touch screen.
function isAppleMobile({ userAgent, maxTouchPoints }: Browser): boolean {
  return (
    /\b(?:iPhone|iPad|iPod)\b/.test(userAgent) ||
    (/\bMacintosh\b/.test(userAgent) && maxTouchPoints > 1)
  );
}

/**
 * The link that opens a title in Plex from `browser`: the app's own address in place on an
 * iPhone or iPad, where a new tab would stay behind empty, else Plex's web app in a new tab.
 */
export function plexAnchor(listing: PlexListing, browser: Browser) {
  return isAppleMobile(browser)
    ? { href: listing.app_url }
    : { href: listing.web_url, target: "_blank", rel: "noreferrer" };
}
