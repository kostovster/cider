import { describe, expect, it } from "vitest";

import { tmdbImage } from "@/lib/tmdbImage";

function decodeProxied(proxied: string): string {
  const url = new URL(proxied, "http://localhost");
  expect(url.pathname).toBe("/api/artwork");
  const inner = url.searchParams.get("url");
  expect(inner).not.toBeNull();
  return inner ?? "";
}

describe("tmdbImage", () => {
  it("routes an artwork URL through the /api/artwork cache proxy", () => {
    const proxied = tmdbImage("https://image.tmdb.org/t/p/original/abc123.jpg", "w342");
    expect(proxied.startsWith("/api/artwork?url=")).toBe(true);
  });

  it("rewrites the TMDB size segment to the requested rendition inside the proxied URL", () => {
    expect(decodeProxied(tmdbImage("https://image.tmdb.org/t/p/original/abc123.jpg", "w342"))).toBe(
      "https://image.tmdb.org/t/p/w342/abc123.jpg",
    );
  });

  it("rewrites an already-sized segment to the requested one", () => {
    expect(decodeProxied(tmdbImage("https://image.tmdb.org/t/p/w780/deadbeef.jpg", "w500"))).toBe(
      "https://image.tmdb.org/t/p/w500/deadbeef.jpg",
    );
  });

  it("only touches the size segment, leaving host and hash intact", () => {
    expect(decodeProxied(tmdbImage("https://image.tmdb.org/t/p/original/w780x.jpg", "w185"))).toBe(
      "https://image.tmdb.org/t/p/w185/w780x.jpg",
    );
  });

  it("proxies a non-TMDB URL verbatim (size segment left untouched)", () => {
    expect(decodeProxied(tmdbImage("https://img.example/dune2.jpg", "w342"))).toBe(
      "https://img.example/dune2.jpg",
    );
  });

  it("does not rewrite a look-alike /t/p/ path on another host before proxying", () => {
    expect(decodeProxied(tmdbImage("https://evil.example/t/p/original/hash.jpg", "w342"))).toBe(
      "https://evil.example/t/p/original/hash.jpg",
    );
    expect(
      decodeProxied(tmdbImage("https://cdn.image.tmdb.org/t/p/original/hash.jpg", "w342")),
    ).toBe("https://cdn.image.tmdb.org/t/p/original/hash.jpg");
  });

  it("passes an empty string through unchanged (no proxy wrap)", () => {
    expect(tmdbImage("", "w342")).toBe("");
  });
});
