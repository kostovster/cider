import { describe, expect, it } from "vitest";

import { countries } from "@/lib/countries";

describe("countries", () => {
  it("lists all 249 ISO 3166-1 alpha-2 codes, each once", () => {
    const codes = countries("en").map((country) => country.code);
    expect(codes).toHaveLength(249);
    expect(new Set(codes).size).toBe(249);
    expect(codes.every((code) => /^[A-Z]{2}$/.test(code))).toBe(true);
  });

  it("names each code in the requested locale", () => {
    const byCode = new Map(countries("en").map((country) => [country.code, country.name]));
    expect(byCode.get("US")).toBe("United States");
    expect(byCode.get("GB")).toBe("United Kingdom");
    expect(new Map(countries("de").map((c) => [c.code, c.name])).get("DE")).toBe("Deutschland");
  });

  it("sorts by name, not by code", () => {
    const names = countries("en").map((country) => country.name);
    expect(names).toEqual([...names].sort((a, b) => a.localeCompare(b, "en")));
    expect(names[0]).toBe("Afghanistan");
  });
});
