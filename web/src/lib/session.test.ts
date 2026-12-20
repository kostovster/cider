import { afterEach, describe, expect, it, vi } from "vitest";

import { readCsrfToken } from "@/lib/session";

function stubCookie(value: string): void {
  Object.defineProperty(document, "cookie", {
    configurable: true,
    get: () => value,
  });
}

describe("readCsrfToken", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("reads the cider_csrf cookie value (the unified S1 name)", () => {
    stubCookie("cider_csrf=tok-123; other=x");
    expect(readCsrfToken()).toBe("tok-123");
  });

  it("does NOT read the retired cider_request_csrf cookie", () => {
    // Only the old portal cookie is present — the helper must not fall back to
    // it.
    stubCookie("cider_request_csrf=stale-old");
    expect(readCsrfToken()).toBeNull();
  });

  it("returns null when no CSRF cookie is present", () => {
    stubCookie("theme=dark");
    expect(readCsrfToken()).toBeNull();
  });
});
