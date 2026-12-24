/** The admin app's Home; signed out, its sign-in stands there. */
export const ADMIN_HOME = "/admin";

export const REQUESTS_PATH = `${ADMIN_HOME}/requests`;

export const SCAN_REVIEW_PATH = `${ADMIN_HOME}/library/review`;

export const DOWNLOADS_PATH = `${ADMIN_HOME}/downloads`;

/** Which outcomes Downloads' history lists. */
export type HistoryFilter = "all" | "imported" | "failed";

/** The search parameter naming the filter Downloads' history opens on. */
export const HISTORY_PARAM = "history";

type DownloadsPlace =
  { readonly part: "downloading" } | { readonly part: "history"; readonly filter: HistoryFilter };

/** The parts of Downloads, each the anchor a link opens the page at. */
export type DownloadsPart = DownloadsPlace["part"];

/** Downloads opened at one of its parts: `/admin/downloads?history=failed#history`. */
export function downloadsPath(place: DownloadsPlace): string {
  const query = place.part === "history" ? `?${HISTORY_PARAM}=${place.filter}` : "";
  return `${DOWNLOADS_PATH}${query}#${place.part}`;
}

/** The request portal's root, where its sign-in stands. */
export const PORTAL_ROOT = "/request";

/** The portal's Browse, where a signed-in visitor lands. */
export const PORTAL_HOME = `${PORTAL_ROOT}/browse`;

export const PORTAL_REQUESTS = `${PORTAL_ROOT}/me`;

export const PORTAL_ACCOUNT = `${PORTAL_ROOT}/account`;
