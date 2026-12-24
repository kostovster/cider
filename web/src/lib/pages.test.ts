import { describe, expect, it } from "vitest";

import {
  ADMIN_HOME,
  DOWNLOADS_PATH,
  downloadsPath,
  HISTORY_PARAM,
  PORTAL_ACCOUNT,
  PORTAL_HOME,
  PORTAL_REQUESTS,
  PORTAL_ROOT,
  REQUESTS_PATH,
  SCAN_REVIEW_PATH,
} from "@/lib/pages";

describe("the pages' addresses", () => {
  it("names the admin app's pages", () => {
    expect([ADMIN_HOME, DOWNLOADS_PATH, REQUESTS_PATH, SCAN_REVIEW_PATH]).toEqual([
      "/admin",
      "/admin/downloads",
      "/admin/requests",
      "/admin/library/review",
    ]);
  });

  it("names the portal's pages", () => {
    expect([PORTAL_ROOT, PORTAL_HOME, PORTAL_REQUESTS, PORTAL_ACCOUNT]).toEqual([
      "/request",
      "/request/browse",
      "/request/me",
      "/request/account",
    ]);
  });
});

describe("downloadsPath", () => {
  it("opens Downloads at what it is downloading", () => {
    expect(downloadsPath({ part: "downloading" })).toBe("/admin/downloads#downloading");
  });

  it("opens Downloads at its history under a filter", () => {
    const path = downloadsPath({ part: "history", filter: "failed" });
    expect(path).toBe("/admin/downloads?history=failed#history");
    expect(new URL(path, "http://cider").searchParams.get(HISTORY_PARAM)).toBe("failed");
  });
});
