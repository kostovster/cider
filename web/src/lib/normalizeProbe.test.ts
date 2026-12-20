import { describe, expect, it } from "vitest";

import { ApiError } from "@/lib/api";
import { normalizeProbe, runProbe } from "@/lib/normalizeProbe";

describe("normalizeProbe", () => {
  it("maps a healthy ProbeResult to ok with its detail", () => {
    expect(normalizeProbe({ status: "healthy", detail: "v4.6.0" })).toEqual({
      ok: true,
      message: "Connection healthy.",
      detail: "v4.6.0",
    });
  });

  it("an unhealthy probe reads Connection failed.", () => {
    expect(normalizeProbe({ status: "unhealthy", detail: "401" })).toEqual({
      ok: false,
      message: "Connection failed.",
      detail: "401",
    });
  });

  it("a null detail is left out", () => {
    expect(normalizeProbe({ status: "unhealthy", detail: null })).toEqual({
      ok: false,
      message: "Connection failed.",
    });
  });

  it("a rate-limited Test reads plain words, never the raw wire status", () => {
    const result = normalizeProbe({ status: "rate_limited", detail: "indexer rate limited" });
    expect(result.message).not.toBe("rate_limited");
    expect(result).toEqual({
      ok: false,
      tone: "slowed",
      message: "Slowed down by the site.",
      detail: "indexer rate limited",
    });
  });
});

describe("runProbe", () => {
  it("reads the probe's answer", async () => {
    await expect(runProbe(() => Promise.resolve({ status: "healthy" }))).resolves.toEqual({
      ok: true,
      message: "Connection healthy.",
    });
  });

  it("a request that got no verdict is a failed probe carrying its reason", async () => {
    const refused = () => Promise.reject(new ApiError(400, "bad_request", "url must not be empty"));
    await expect(runProbe(refused)).resolves.toEqual({
      ok: false,
      message: "Test failed.",
      detail: "url must not be empty",
    });
  });
});
