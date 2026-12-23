import { describe, expect, it } from "vitest";

import { PORTAL_HOME } from "@/lib/pages";
import { portalRedirectTo } from "@/routes/request/redirect";

describe("portalRedirectTo", () => {
  it("restores a deep link inside the portal", () => {
    expect(portalRedirectTo("/request/browse/movies/12345")).toBe("/request/browse/movies/12345");
  });

  it("preserves a query string on the restored path", () => {
    expect(portalRedirectTo("/request/browse?q=dune")).toBe("/request/browse?q=dune");
  });

  it("falls back home when no destination was captured", () => {
    expect(portalRedirectTo(undefined)).toBe(PORTAL_HOME);
    expect(portalRedirectTo(null)).toBe(PORTAL_HOME);
  });

  it("refuses a destination outside the portal", () => {
    expect(portalRedirectTo("/admin/settings/access")).toBe(PORTAL_HOME);
  });

  it("refuses the login route itself, which would bounce the user back", () => {
    expect(portalRedirectTo("/request")).toBe(PORTAL_HOME);
  });

  it("refuses an absolute or protocol-relative URL", () => {
    expect(portalRedirectTo("https://evil.example/request/browse")).toBe(PORTAL_HOME);
    expect(portalRedirectTo("//evil.example/request/browse")).toBe(PORTAL_HOME);
  });

  it("refuses a non-string state value", () => {
    expect(portalRedirectTo({ pathname: "/request/browse" })).toBe(PORTAL_HOME);
  });
});
