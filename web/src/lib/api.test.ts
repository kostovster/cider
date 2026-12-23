import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { http, HttpResponse } from "msw";

import { loginRateLimited } from "@/test/fixtures";
import { server } from "@/test/server";
import { api, ApiError, errorMessage, isConflict, isLibraryOff, isNotFound } from "@/lib/api";

// Every request rides `credentials: "include"` (cookie auth) and every MUTATION echoes the session-bound CSRF token from the `cider_csrf` cookie in `X-CSRF-Token`.
function stubCsrfCookie(value: string): void {
  Object.defineProperty(document, "cookie", {
    configurable: true,
    get: () => `cider_csrf=${value}`,
  });
}

describe("admin api session + CSRF", () => {
  beforeEach(() => {
    stubCsrfCookie("csrf-admin-xyz");
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("sends credentials:include and no X-API-Key on a GET", async () => {
    let apiKey: string | null = "unset";
    server.use(
      http.get("/api/movies", ({ request }) => {
        apiKey = request.headers.get("X-API-Key");
        return HttpResponse.json([]);
      }),
    );
    const fetchSpy = vi.spyOn(globalThis, "fetch");

    await api.listMovies();

    expect(fetchSpy.mock.calls[0]?.[1]?.credentials).toBe("include");
    expect(apiKey).toBeNull();
  });

  it("echoes X-CSRF-Token from the cider_csrf cookie on a mutation", async () => {
    let csrf: string | null = null;
    server.use(
      http.post("/api/admin/requests/:id/approve", ({ request }) => {
        csrf = request.headers.get("X-CSRF-Token");
        return HttpResponse.json({});
      }),
    );

    await api.approveRequest(1);

    expect(csrf).toBe("csrf-admin-xyz");
  });

  // The session endpoints answer with an EMPTY body: login/logout/change-password
  // return 200 and bootstrap returns 201 with no JSON. `request()` must resolve
  // these to `undefined` rather than throwing on `res.json()` of a blank body —
  // regressing this silently breaks the entire login flow.
  it("resolves an empty 200-body mutation instead of rejecting on empty JSON", async () => {
    server.use(http.post("/api/login", () => new HttpResponse(null, { status: 200 })));

    await expect(api.login({ username: "ivan", password: "hunter2" })).resolves.toBeUndefined();
  });

  it("resolves an empty 201-body mutation (bootstrap) instead of rejecting", async () => {
    server.use(http.post("/api/bootstrap", () => new HttpResponse(null, { status: 201 })));

    await expect(
      api.bootstrap({ username: "root", password: "s3cret", token: "boot-tok" }),
    ).resolves.toBeUndefined();
  });
});

describe("a throttled sign-in", () => {
  it("carries the seconds to wait from its envelope", async () => {
    server.use(http.post("/api/login", () => loginRateLimited(120)));

    const error: unknown = await api
      .login({ username: "ivan", password: "x" })
      .catch((e: unknown) => e);

    expect(error).toBeInstanceOf(ApiError);
    // The message and apiKeyCount are left out: this test pins the wait the envelope carries.
    expect(error).toMatchObject({ status: 429, code: "rate_limited", retryAfter: 120 });
  });
});

describe("isNotFound", () => {
  it("is true only for an ApiError carrying a 404", () => {
    expect(isNotFound(new ApiError(404, "not_found", "gone"))).toBe(true);
    expect(isNotFound(new ApiError(500, "internal", "boom"))).toBe(false);
    expect(isNotFound(new Error("network down"))).toBe(false);
    expect(isNotFound(null)).toBe(false);
  });
});

describe("isConflict", () => {
  it("is true only for an ApiError carrying a 409", () => {
    expect(isConflict(new ApiError(409, "conflict", "already there"))).toBe(true);
    expect(isConflict(new ApiError(404, "not_found", "gone"))).toBe(false);
    expect(isConflict(new Error("network down"))).toBe(false);
  });
});

describe("isLibraryOff", () => {
  it("is true only for a 503 carrying the unavailable envelope", () => {
    expect(isLibraryOff(new ApiError(503, "unavailable", "tv library disabled"))).toBe(true);
    expect(isLibraryOff(new ApiError(503, "timeout", "request timed out"))).toBe(false);
    expect(isLibraryOff(new ApiError(500, "unavailable", "boom"))).toBe(false);
    expect(isLibraryOff(new Error("network down"))).toBe(false);
  });
});

// File ids are reused, so each file delete echoes the path and size of the file row the page listed and the server deletes only a row still holding both.
describe("file deletes echo the listed file", () => {
  const listed = {
    id: 42,
    path: "/data/media/Am\u00e9lie (2001) & Co/Am\u00e9lie 1080p.mkv",
    size_bytes: 8_100_000_000,
  };
  const echo = { path: listed.path, size_bytes: "8100000000" };

  function captureDelete(pattern: string): () => unknown {
    let seen: unknown = null;
    server.use(
      http.delete(pattern, ({ request }) => {
        const url = new URL(request.url);
        seen = {
          method: request.method,
          path: url.pathname,
          query: Object.fromEntries(url.searchParams),
        };
        return HttpResponse.json({ blocklisted: false, blocklist_unresolved: false });
      }),
    );
    return () => seen;
  }

  it("sends the listed file with a movie file delete", async () => {
    const seen = captureDelete("/api/movies/:id/files/:fileId");

    await api.deleteMovieFile(7, listed, { kind: "delete", fromDisk: true, blocklist: false });

    expect(seen()).toEqual({
      method: "DELETE",
      path: "/api/movies/7/files/42",
      query: { ...echo, delete_from_disk: "true", blocklist_release: "false" },
    });
  });

  it("sends the listed file with an episode file delete", async () => {
    const seen = captureDelete("/api/series/:id/episodes/:episodeId/files/:fileId");

    await api.deleteEpisodeFile(3, 11, listed, {
      kind: "delete",
      fromDisk: false,
      blocklist: true,
    });

    expect(seen()).toEqual({
      method: "DELETE",
      path: "/api/series/3/episodes/11/files/42",
      query: { ...echo, delete_from_disk: "false", blocklist_release: "true" },
    });
  });

  it("asks for another copy in place of the two choices it includes", async () => {
    const seen = captureDelete("/api/albums/:albumId/files/:fileId");

    await api.deleteAlbumFile(5, listed, { kind: "get_another" });

    expect(seen()).toEqual({
      method: "DELETE",
      path: "/api/albums/5/files/42",
      query: { ...echo, get_another_copy: "true" },
    });
  });

  it("names the one files flag on every title delete", async () => {
    const seen: string[] = [];
    server.use(
      http.delete("/api/:kind/:id", ({ request }) => {
        const url = new URL(request.url);
        seen.push(`${url.pathname}?${url.searchParams.toString()}`);
        return new HttpResponse(null, { status: 204 });
      }),
    );

    await api.deleteMovie(1, true);
    await api.deleteSeries(2, false);
    await api.deleteArtist(3, true);
    await api.deleteAlbum(4, false);

    expect(seen).toEqual([
      "/api/movies/1?delete_files=true",
      "/api/series/2?delete_files=false",
      "/api/artists/3?delete_files=true",
      "/api/albums/4?delete_files=false",
    ]);
  });
});

describe("unsaved-settings probes", () => {
  function capturePost(pattern: string): () => unknown {
    let seen: unknown = null;
    server.use(
      http.post(pattern, async ({ request }) => {
        seen = { path: new URL(request.url).pathname, body: await request.json() };
        return HttpResponse.json({ status: "unhealthy", detail: "connection refused" });
      }),
    );
    return () => seen;
  }

  it("posts an indexer's unsaved changes and returns the probe verdict", async () => {
    const seen = capturePost("/api/indexers/test");

    const result = await api.probeIndexer({
      mode: "existing",
      id: 4,
      changes: { url: "https://idx.example" },
    });

    expect(seen()).toEqual({
      path: "/api/indexers/test",
      body: { mode: "existing", id: 4, changes: { url: "https://idx.example" } },
    });
    expect(result).toEqual({ status: "unhealthy", detail: "connection refused" });
  });

  it("posts a new download client's settings", async () => {
    const seen = capturePost("/api/download-clients/test");
    const client = {
      name: "qbit",
      kind: "qbittorrent",
      url: "http://qbit.lan:8080",
      auth_kind: "subnet",
      enabled: true,
    };

    await api.probeDownloadClient({ mode: "new", download_client: client });

    expect(seen()).toEqual({
      path: "/api/download-clients/test",
      body: { mode: "new", download_client: client },
    });
  });
});

describe("errorMessage", () => {
  it("says the server's message for an API error and the fallback otherwise", () => {
    expect(errorMessage(new ApiError(500, "internal", "database is locked"), "Failed.")).toBe(
      "database is locked",
    );
    expect(errorMessage(new TypeError("network"), "Failed.")).toBe("Failed.");
  });
});
