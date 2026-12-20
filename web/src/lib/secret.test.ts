import { describe, expect, it } from "vitest";

import { applySecret } from "@/lib/secret";

describe("applySecret (omit-when-blank)", () => {
  it("omits the field entirely when the value is blank, keeping the stored secret intact", () => {
    expect(applySecret({ enabled: true }, "api_key", "")).toEqual({
      enabled: true,
    });
    expect(applySecret({ enabled: true }, "api_key", "   ")).toEqual({
      enabled: true,
    });
  });

  it("includes the field only when a non-blank value was typed", () => {
    expect(applySecret({ enabled: true }, "api_key", "ck_live_123")).toEqual({
      enabled: true,
      api_key: "ck_live_123",
    });
  });
});
