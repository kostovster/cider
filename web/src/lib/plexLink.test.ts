import { describe, expect, it } from "vitest";

import { plexAnchor } from "@/lib/plexLink";

const LISTING = {
  kind: "listed",
  web_url: "https://app.plex.tv/desktop/#!/server/abc/details?key=%2Flibrary%2Fmetadata%2F7",
  app_url: "plex://preplay/?metadataKey=%2Flibrary%2Fmetadata%2F7&server=abc",
} as const;

const APP = { href: LISTING.app_url };
const WEB = { href: LISTING.web_url, target: "_blank", rel: "noreferrer" };

const MAC =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

describe("plexAnchor", () => {
  it.each([
    [
      "an iPhone",
      "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1",
      5,
      APP,
    ],
    [
      "an iPad asking for the phone's page",
      "Mozilla/5.0 (iPad; CPU OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1",
      5,
      APP,
    ],
    ["an iPad, which says it is a Mac", MAC, 5, APP],
    ["a Mac", MAC, 0, WEB],
    [
      "an Android phone",
      "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Mobile Safari/537.36",
      5,
      WEB,
    ],
    [
      "a Windows laptop with a touch screen",
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36",
      10,
      WEB,
    ],
  ])("opens the right address on %s", (_, userAgent, maxTouchPoints, anchor) => {
    expect(plexAnchor(LISTING, { userAgent, maxTouchPoints })).toEqual(anchor);
  });
});
