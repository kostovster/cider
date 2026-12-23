import { describe, expect, it } from "vitest";

import { ApiError } from "@/lib/api";
import { asksForHome, normalizeProbe, runProbe } from "@/lib/normalizeProbe";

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
      cause: "slowed",
      message: "Slowed down by the site.",
      detail: "indexer rate limited",
    });
  });

  it("an address only the local-network switch refuses asks for the home network", () => {
    const result = normalizeProbe({ status: "local_network_refused", detail: "private" });
    expect(result).toEqual({
      ok: false,
      cause: "home-network",
      message: "Connection failed.",
      detail: "private",
    });
    expect(asksForHome(result)).toBe(true);
    expect(asksForHome(normalizeProbe({ status: "unhealthy", detail: "private" }))).toBe(false);
  });
});

describe("runProbe", () => {
  it("reads the probe's answer", async () => {
    await expect(runProbe(() => Promise.resolve({ status: "healthy" }))).resolves.toEqual({
      ok: true,
      message: "Connection healthy.",
    });
  });

  it("a request refused for the home network asks for it, any other 400 does not", async () => {
    const refusal = (code: string) =>
      runProbe(() => Promise.reject(new ApiError(400, code, "a guard's sentence")));
    expect(asksForHome(await refusal("local_network_refused"))).toBe(true);
    expect(asksForHome(await refusal("bad_request"))).toBe(false);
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
