import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { http, HttpResponse } from "msw";

import {
  ANY_BODY,
  ANY_BODY_SENT,
  expectRequest,
  signal,
  type ClientRequest,
} from "@/test/client-requests";
import { server } from "@/test/server";
import { RequestApiError, RequestAuthError, requestApi } from "@/lib/requestApi";
import { apiError } from "@/test/fixtures";

const REQUESTS: Record<keyof typeof requestApi, ClientRequest> = {
  logout: [() => requestApi.logout(), "POST /api/request/logout"],
  me: [() => requestApi.me(signal), "GET /api/request/me"],
  browseMovies: [
    () => requestApi.browseMovies("a & b", signal),
    "GET /api/request/browse/movies?q=a+%26+b",
  ],
  browseSeries: [
    () => requestApi.browseSeries("a & b", signal),
    "GET /api/request/browse/series?q=a+%26+b",
  ],
  movieDetail: [() => requestApi.movieDetail(7, signal), "GET /api/request/browse/movies/7"],
  seriesDetail: [() => requestApi.seriesDetail(7, signal), "GET /api/request/browse/series/7"],
  createMovieRequest: [
    () => requestApi.createMovieRequest(ANY_BODY),
    `POST /api/request/movies ${ANY_BODY_SENT}`,
  ],
  createSeriesRequest: [
    () => requestApi.createSeriesRequest(ANY_BODY),
    `POST /api/request/series ${ANY_BODY_SENT}`,
  ],
  myRequests: [() => requestApi.myRequests(signal), "GET /api/request/me/requests"],
  cancelRequest: [() => requestApi.cancelRequest(7), "DELETE /api/request/me/requests/7"],
  changePassword: [
    () => requestApi.changePassword(ANY_BODY),
    `POST /api/me/password ${ANY_BODY_SENT}`,
  ],
};

describe("the request each method makes", () => {
  it.each(Object.entries(REQUESTS))("%s", async (_method, request) => {
    await expectRequest(request);
  });
});

// `setCsrfCookie` writes only the new name; the mutation tests assert the token is echoed, and `reads cider_csrf, not the retired cider_request_csrf` pins the rename.
function setCsrfCookie(value: string): void {
  Object.defineProperty(document, "cookie", {
    configurable: true,
    get: () => `cider_csrf=${value}`,
  });
}

describe("requestApi", () => {
  beforeEach(() => {
    setCsrfCookie("csrf-token-abc");
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("sends credentials:include and no CSRF header on GET", async () => {
    let capturedCredentials: RequestCredentials | undefined;
    let capturedCsrf: string | null = null;
    server.use(
      http.get("/api/request/me", ({ request }) => {
        capturedCsrf = request.headers.get("X-CSRF-Token");
        return HttpResponse.json({
          id: 1,
          username: "ivan",
          auto_approve: false,
        });
      }),
    );
    const fetchSpy = vi.spyOn(globalThis, "fetch");

    await requestApi.me();

    capturedCredentials = fetchSpy.mock.calls[0]?.[1]?.credentials;
    expect(capturedCredentials).toBe("include");
    expect(capturedCsrf).toBeNull();
  });

  it("attaches the X-CSRF-Token header from the cider_csrf cookie on POST", async () => {
    let capturedCsrf: string | null = null;
    server.use(
      http.post("/api/request/movies", ({ request }) => {
        capturedCsrf = request.headers.get("X-CSRF-Token");
        return HttpResponse.json(
          { id: 9, kind: "movie", status: "pending", title: "X", season_partial: [] },
          { status: 201 },
        );
      }),
    );

    await requestApi.createMovieRequest({ tmdb_id: 42 });

    expect(capturedCsrf).toBe("csrf-token-abc");
  });

  it("attaches the X-CSRF-Token header on DELETE", async () => {
    let capturedCsrf: string | null = null;
    server.use(
      http.delete("/api/request/me/requests/:id", ({ request }) => {
        capturedCsrf = request.headers.get("X-CSRF-Token");
        return new HttpResponse(null, { status: 204 });
      }),
    );

    await requestApi.cancelRequest(7);

    expect(capturedCsrf).toBe("csrf-token-abc");
  });

  it("reads cider_csrf, not the retired cider_request_csrf, on a mutation", async () => {
    // Both cookies present with different values: the new name must win.
    Object.defineProperty(document, "cookie", {
      configurable: true,
      get: () => "cider_request_csrf=OLD-do-not-use; cider_csrf=NEW-correct",
    });
    let capturedCsrf: string | null = null;
    server.use(
      http.post("/api/request/movies", ({ request }) => {
        capturedCsrf = request.headers.get("X-CSRF-Token");
        return HttpResponse.json(
          { id: 9, kind: "movie", status: "pending", title: "X", season_partial: [] },
          { status: 201 },
        );
      }),
    );

    await requestApi.createMovieRequest({ tmdb_id: 42 });

    expect(capturedCsrf).toBe("NEW-correct");
  });

  it("maps a 401 to a distinct RequestAuthError", async () => {
    server.use(http.get("/api/request/me", () => new HttpResponse(null, { status: 401 })));

    await expect(requestApi.me()).rejects.toBeInstanceOf(RequestAuthError);
  });

  it("maps a non-401 error to RequestApiError carrying the status", async () => {
    server.use(
      http.get("/api/request/browse/movies", () => apiError(502, "upstream", "tmdb down")),
    );

    const err = await requestApi.browseMovies("dune").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(RequestApiError);
    expect((err as RequestApiError).status).toBe(502);
    expect((err as RequestApiError).message).toBe("tmdb down");
  });

  it("passes the q query parameter through on browse search", async () => {
    let capturedUrl = "";
    server.use(
      http.get("/api/request/browse/movies", ({ request }) => {
        capturedUrl = request.url;
        return HttpResponse.json([]);
      }),
    );

    await requestApi.browseMovies("dune");

    expect(new URL(capturedUrl).searchParams.get("q")).toBe("dune");
  });

  it("omits the q parameter for empty discovery queries", async () => {
    let capturedUrl = "";
    server.use(
      http.get("/api/request/browse/series", ({ request }) => {
        capturedUrl = request.url;
        return HttpResponse.json([]);
      }),
    );

    await requestApi.browseSeries("");

    expect(new URL(capturedUrl).searchParams.has("q")).toBe(false);
  });

  it("returns undefined for a 204 logout", async () => {
    server.use(http.post("/api/request/logout", () => new HttpResponse(null, { status: 204 })));

    await expect(requestApi.logout()).resolves.toBeUndefined();
  });

  it("changes the password and resolves the server's empty 200 as success", async () => {
    let captured: unknown = null;
    let capturedCsrf: string | null = null;
    server.use(
      http.post("/api/me/password", async ({ request }) => {
        captured = await request.json();
        capturedCsrf = request.headers.get("X-CSRF-Token");
        return new HttpResponse(null, { status: 200 });
      }),
    );

    await expect(
      requestApi.changePassword({ current_password: "old-pass", new_password: "new-pass" }),
    ).resolves.toBeUndefined();
    expect(captured).toEqual({ current_password: "old-pass", new_password: "new-pass" });
    expect(capturedCsrf).toBe("csrf-token-abc");
  });

  it("maps a 401 on the password change to RequestAuthError", async () => {
    server.use(http.post("/api/me/password", () => new HttpResponse(null, { status: 401 })));

    await expect(
      requestApi.changePassword({ current_password: "wrong", new_password: "new-pass" }),
    ).rejects.toBeInstanceOf(RequestAuthError);
  });
});
