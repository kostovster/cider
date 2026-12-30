import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { http, HttpResponse } from "msw";

import {
  ANY_BODY,
  ANY_BODY_SENT,
  expectRequest,
  signal,
  type ClientRequest,
} from "@/test/client-requests";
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
  // return 200 and bootstrap returns 201 with no JSON. The client must resolve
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

const LISTED = { id: 42, path: "/data/Amélie & Co/a b.mkv", size_bytes: 8_100_000_000 };
const LISTED_SENT = "path=%2Fdata%2FAm%C3%A9lie+%26+Co%2Fa+b.mkv&size_bytes=8100000000";
const FROM_LIBRARY = { kind: "delete", fromDisk: false, blocklist: true } as const;

const REQUESTS: Record<keyof typeof api, ClientRequest> = {
  getMe: [() => api.getMe(signal), "GET /api/me"],
  login: [() => api.login(ANY_BODY), `POST /api/login ${ANY_BODY_SENT}`],
  logout: [() => api.logout(), "POST /api/logout"],
  bootstrapStatus: [() => api.bootstrapStatus(signal), "GET /api/bootstrap/status"],
  bootstrap: [() => api.bootstrap(ANY_BODY), `POST /api/bootstrap ${ANY_BODY_SENT}`],
  changePassword: [() => api.changePassword(ANY_BODY), `POST /api/me/password ${ANY_BODY_SENT}`],
  listMySessions: [() => api.listMySessions(signal), "GET /api/me/sessions"],
  signOutMyOtherSessions: [
    () => api.signOutMyOtherSessions(),
    "POST /api/me/sessions/sign-out-others",
  ],

  getHome: [() => api.getHome(signal), "GET /api/home"],
  getDownloads: [() => api.getDownloads(signal), "GET /api/downloads"],
  listTitleDays: [
    () => api.listTitleDays({ cursor: "a=1", limit: 25, show: "failed" }, signal),
    "GET /api/activity/days?cursor=a%3D1&limit=25&show=failed",
  ],
  pauseQueueItem: [() => api.pauseQueueItem("a/b ?"), "POST /api/queue/a%2Fb%20%3F/pause"],
  resumeQueueItem: [() => api.resumeQueueItem("a/b ?"), "POST /api/queue/a%2Fb%20%3F/resume"],
  removeQueueItem: [
    () => api.removeQueueItem("a/b ?", false),
    "DELETE /api/queue/a%2Fb%20%3F?delete_files=false",
  ],
  listBlocklist: [() => api.listBlocklist(signal), "GET /api/blocklist"],
  deleteBlocklist: [() => api.deleteBlocklist("a/b #"), "DELETE /api/blocklist/a%2Fb%20%23"],

  listIndexers: [() => api.listIndexers(signal), "GET /api/indexers"],
  createIndexer: [() => api.createIndexer(ANY_BODY), `POST /api/indexers ${ANY_BODY_SENT}`],
  updateIndexer: [() => api.updateIndexer(7, ANY_BODY), `PATCH /api/indexers/7 ${ANY_BODY_SENT}`],
  deleteIndexer: [() => api.deleteIndexer(7), "DELETE /api/indexers/7"],
  testIndexer: [() => api.testIndexer(7), "POST /api/indexers/7/test"],
  probeIndexer: [() => api.probeIndexer(ANY_BODY), `POST /api/indexers/test ${ANY_BODY_SENT}`],
  listDownloadClients: [() => api.listDownloadClients(signal), "GET /api/download-clients"],
  createDownloadClient: [
    () => api.createDownloadClient(ANY_BODY),
    `POST /api/download-clients ${ANY_BODY_SENT}`,
  ],
  updateDownloadClient: [
    () => api.updateDownloadClient(7, ANY_BODY),
    `PATCH /api/download-clients/7 ${ANY_BODY_SENT}`,
  ],
  deleteDownloadClient: [() => api.deleteDownloadClient(7), "DELETE /api/download-clients/7"],
  testDownloadClient: [() => api.testDownloadClient(7), "POST /api/download-clients/7/test"],
  probeDownloadClient: [
    () => api.probeDownloadClient(ANY_BODY),
    `POST /api/download-clients/test ${ANY_BODY_SENT}`,
  ],
  listWebhooks: [() => api.listWebhooks(signal), "GET /api/webhooks"],
  searchLibrary: [() => api.searchLibrary("a & b", signal), "GET /api/library/search?q=a+%26+b"],

  listMovies: [() => api.listMovies(signal), "GET /api/movies"],
  addMovie: [() => api.addMovie(ANY_BODY), `POST /api/movies ${ANY_BODY_SENT}`],
  getMovie: [() => api.getMovie(7, signal), "GET /api/movies/7"],
  updateMovie: [() => api.updateMovie(7, ANY_BODY), `PATCH /api/movies/7 ${ANY_BODY_SENT}`],
  deleteMovie: [() => api.deleteMovie(7, true), "DELETE /api/movies/7?delete_files=true"],
  movieHistory: [() => api.movieHistory(7, signal), "GET /api/movies/7/history"],
  movieAcquisition: [() => api.movieAcquisition(7, signal), "GET /api/movies/7/acquisition"],
  searchMovie: [() => api.searchMovie(7), "POST /api/movies/7/search"],
  grabMovie: [() => api.grabMovie(7, ANY_BODY), `POST /api/movies/7/grab ${ANY_BODY_SENT}`],
  searchMissingMovie: [() => api.searchMissingMovie(7), "POST /api/movies/7/search-missing"],
  refreshMovie: [() => api.refreshMovie(7), "POST /api/movies/7/refresh"],
  listMovieFiles: [() => api.listMovieFiles(7, signal), "GET /api/movies/7/files"],
  deleteMovieFile: [
    () => api.deleteMovieFile(7, LISTED, FROM_LIBRARY),
    `DELETE /api/movies/7/files/42?${LISTED_SENT}&delete_from_disk=false&blocklist_release=true`,
  ],
  lookupMovies: [() => api.lookupMovies("a & b", signal), "GET /api/movies/lookup?query=a+%26+b"],

  listSeries: [() => api.listSeries(signal), "GET /api/series"],
  addSeries: [() => api.addSeries(ANY_BODY), `POST /api/series ${ANY_BODY_SENT}`],
  getSeries: [() => api.getSeries(7, signal), "GET /api/series/7"],
  deleteSeries: [() => api.deleteSeries(7, true), "DELETE /api/series/7?delete_files=true"],
  setSeriesAliases: [
    () => api.setSeriesAliases(7, ANY_BODY),
    `PUT /api/series/7/aliases ${ANY_BODY_SENT}`,
  ],
  listEpisodes: [() => api.listEpisodes(7, signal), "GET /api/series/7/episodes"],
  setNewSeasonsMonitored: [
    () => api.setNewSeasonsMonitored(7, true),
    'PATCH /api/series/7 {"new_seasons":true}',
  ],
  setSeasonMonitored: [
    () => api.setSeasonMonitored(7, 2, false),
    'PATCH /api/series/7/seasons/2 {"monitored":false}',
  ],
  setEpisodeMonitored: [
    () => api.setEpisodeMonitored(7, 11, true),
    'PATCH /api/series/7/episodes/11 {"monitored":true}',
  ],
  searchSeries: [() => api.searchSeries(7), "POST /api/series/7/search"],
  searchMissingSeries: [() => api.searchMissingSeries(7), "POST /api/series/7/search-missing"],
  refreshSeries: [() => api.refreshSeries(7), "POST /api/series/7/refresh"],
  searchSeason: [() => api.searchSeason(7, 2), "POST /api/series/7/seasons/2/search"],
  searchEpisode: [() => api.searchEpisode(7, 11), "POST /api/series/7/episodes/11/search"],
  grabSeries: [() => api.grabSeries(7, ANY_BODY), `POST /api/series/7/grab ${ANY_BODY_SENT}`],
  grabSeason: [
    () => api.grabSeason(7, 2, ANY_BODY),
    `POST /api/series/7/seasons/2/grab ${ANY_BODY_SENT}`,
  ],
  grabEpisode: [
    () => api.grabEpisode(7, 11, ANY_BODY),
    `POST /api/series/7/episodes/11/grab ${ANY_BODY_SENT}`,
  ],
  seriesOwnedFiles: [() => api.seriesOwnedFiles(7, signal), "GET /api/series/7/owned-files"],
  seriesHistory: [() => api.seriesHistory(7, signal), "GET /api/series/7/history"],
  listEpisodeFiles: [
    () => api.listEpisodeFiles(7, 11, signal),
    "GET /api/series/7/episodes/11/files",
  ],
  deleteEpisodeFile: [
    () => api.deleteEpisodeFile(7, 11, LISTED, { kind: "get_another" }),
    `DELETE /api/series/7/episodes/11/files/42?${LISTED_SENT}&get_another_copy=true`,
  ],
  lookupSeries: [() => api.lookupSeries("a & b", signal), "GET /api/series/lookup?query=a+%26+b"],

  listArtists: [() => api.listArtists(signal), "GET /api/artists"],
  addArtist: [() => api.addArtist(ANY_BODY), `POST /api/artists ${ANY_BODY_SENT}`],
  addArtistAlbum: [
    () => api.addArtistAlbum(7, ANY_BODY),
    `POST /api/artists/7/albums ${ANY_BODY_SENT}`,
  ],
  getStudioAlbums: [
    () => api.getStudioAlbums(7, ANY_BODY),
    `POST /api/artists/7/studio-albums ${ANY_BODY_SENT}`,
  ],
  getArtist: [() => api.getArtist(7, signal), "GET /api/artists/7"],
  updateArtist: [() => api.updateArtist(7, ANY_BODY), `PATCH /api/artists/7 ${ANY_BODY_SENT}`],
  deleteArtist: [() => api.deleteArtist(7, false), "DELETE /api/artists/7?delete_files=false"],
  searchMissingArtist: [() => api.searchMissingArtist(7), "POST /api/artists/7/search-missing"],
  searchAlbum: [() => api.searchAlbum(7, 12), "POST /api/artists/7/albums/12/search"],
  grabAlbum: [
    () => api.grabAlbum(7, 12, ANY_BODY),
    `POST /api/artists/7/albums/12/grab ${ANY_BODY_SENT}`,
  ],
  setAlbumMonitored: [
    () => api.setAlbumMonitored(7, 12, true),
    'PATCH /api/artists/7/albums/12 {"monitored":true}',
  ],
  setTrackMonitored: [
    () => api.setTrackMonitored(7, 12, 13, false),
    'PATCH /api/artists/7/albums/12/tracks/13 {"monitored":false}',
  ],
  searchMissingAlbum: [() => api.searchMissingAlbum(12), "POST /api/albums/12/search-missing"],
  searchAllMissingAlbums: [() => api.searchAllMissingAlbums(), "POST /api/albums/search-missing"],
  getAlbum: [() => api.getAlbum(12, signal), "GET /api/albums/12"],
  deleteAlbum: [() => api.deleteAlbum(12, true), "DELETE /api/albums/12?delete_files=true"],
  refreshAlbum: [() => api.refreshAlbum(12), "POST /api/albums/12/refresh"],
  albumAcquisition: [() => api.albumAcquisition(12, signal), "GET /api/albums/12/acquisition"],
  manualImportDownloads: [
    () => api.manualImportDownloads(12, signal),
    "GET /api/albums/12/manual-import",
  ],
  manualImportFiles: [
    () => api.manualImportFiles(12, 14, signal),
    "GET /api/albums/12/manual-import/14",
  ],
  manualImport: [
    () => api.manualImport(12, 14, ANY_BODY),
    `POST /api/albums/12/manual-import/14 ${ANY_BODY_SENT}`,
  ],
  listAlbumFiles: [() => api.listAlbumFiles(12, signal), "GET /api/albums/12/files"],
  deleteAlbumFile: [
    () => api.deleteAlbumFile(12, LISTED, { kind: "get_another" }),
    `DELETE /api/albums/12/files/42?${LISTED_SENT}&get_another_copy=true`,
  ],
  lookupArtists: [
    () => api.lookupArtists("a & b", signal),
    "GET /api/artists/lookup?query=a+%26+b",
  ],
  lookupAlbums: [() => api.lookupAlbums("a & b", signal), "GET /api/albums/lookup?query=a+%26+b"],

  listMetadataProfiles: [() => api.listMetadataProfiles(signal), "GET /api/metadata-profiles"],
  createMetadataProfile: [
    () => api.createMetadataProfile(ANY_BODY),
    `POST /api/metadata-profiles ${ANY_BODY_SENT}`,
  ],
  updateMetadataProfile: [
    () => api.updateMetadataProfile(7, ANY_BODY),
    `PATCH /api/metadata-profiles/7 ${ANY_BODY_SENT}`,
  ],
  deleteMetadataProfile: [() => api.deleteMetadataProfile(7), "DELETE /api/metadata-profiles/7"],

  calendar: [
    () =>
      api.calendar(
        { start: "2026-12-01T00:00:00+02:00", end: "2027-01-01T00:00:00+02:00", monitored: false },
        signal,
      ),
    "GET /api/calendar?start=2026-12-01T00%3A00%3A00%2B02%3A00" +
      "&end=2027-01-01T00%3A00%3A00%2B02%3A00&monitored=false",
  ],
  listCalendarTokens: [() => api.listCalendarTokens(signal), "GET /api/calendar/tokens"],
  createCalendarToken: [
    () => api.createCalendarToken(ANY_BODY),
    `POST /api/calendar/tokens ${ANY_BODY_SENT}`,
  ],
  revokeCalendarToken: [() => api.revokeCalendarToken(7), "DELETE /api/calendar/tokens/7"],

  listRootFolders: [() => api.listRootFolders(signal), "GET /api/root-folders"],
  createRootFolder: [
    () => api.createRootFolder(ANY_BODY),
    `POST /api/root-folders ${ANY_BODY_SENT}`,
  ],
  deleteRootFolder: [() => api.deleteRootFolder(7), "DELETE /api/root-folders/7"],
  acceptRootFolderCopies: [
    () => api.acceptRootFolderCopies(7),
    "POST /api/root-folders/7/accept-copies",
  ],

  getCleanupSettings: [() => api.getCleanupSettings(signal), "GET /api/cleanup"],
  updateCleanupSettings: [
    () => api.updateCleanupSettings(ANY_BODY),
    `PUT /api/cleanup ${ANY_BODY_SENT}`,
  ],
  listCleanupRuns: [() => api.listCleanupRuns(signal), "GET /api/cleanup/runs"],
  getManualCleanupRun: [() => api.getManualCleanupRun(signal), "GET /api/cleanup/run"],
  startCleanup: [() => api.startCleanup("report"), "POST /api/cleanup/run?mode=report"],
  listCleanupAccounts: [() => api.listCleanupAccounts(signal), "GET /api/cleanup/accounts"],

  getDownloadSettings: [() => api.getDownloadSettings(signal), "GET /api/download-settings"],
  updateDownloadSettings: [
    () => api.updateDownloadSettings(ANY_BODY),
    `PUT /api/download-settings ${ANY_BODY_SENT}`,
  ],
  applyCutoff: [
    () => api.applyCutoff({ dryRun: true }),
    "POST /api/download-settings/apply-cutoff?dry_run=true",
  ],

  getVersion: [() => api.getVersion(signal), "GET /api/version"],
  getReady: [() => api.getReady(signal), "GET /ready"],

  getMetadataSettings: [() => api.getMetadataSettings(signal), "GET /api/metadata-settings"],
  updateMetadataSettings: [
    () => api.updateMetadataSettings(ANY_BODY),
    `PUT /api/metadata-settings ${ANY_BODY_SENT}`,
  ],
  testMetadataSettings: [
    () => api.testMetadataSettings(ANY_BODY),
    `POST /api/metadata-settings/test ${ANY_BODY_SENT}`,
  ],
  getPlexSettings: [() => api.getPlexSettings(signal), "GET /api/plex-settings"],
  updatePlexSettings: [
    () => api.updatePlexSettings(ANY_BODY),
    `PUT /api/plex-settings ${ANY_BODY_SENT}`,
  ],
  testPlexSettings: [
    () => api.testPlexSettings(ANY_BODY),
    `POST /api/plex-settings/test ${ANY_BODY_SENT}`,
  ],
  plexSections: [
    () => api.plexSections(ANY_BODY),
    `POST /api/plex-settings/sections ${ANY_BODY_SENT}`,
  ],
  getJellyfinSettings: [() => api.getJellyfinSettings(signal), "GET /api/jellyfin-settings"],
  updateJellyfinSettings: [
    () => api.updateJellyfinSettings(ANY_BODY),
    `PUT /api/jellyfin-settings ${ANY_BODY_SENT}`,
  ],
  testJellyfinSettings: [
    () => api.testJellyfinSettings(ANY_BODY),
    `POST /api/jellyfin-settings/test ${ANY_BODY_SENT}`,
  ],
  getSecurityStatus: [() => api.getSecurityStatus(signal), "GET /api/security-status"],
  getSetupStatus: [() => api.getSetupStatus(signal), "GET /api/setup/status"],
  completeSetup: [() => api.completeSetup(), "PUT /api/setup/status"],

  scanStatus: [() => api.scanStatus(signal), "GET /api/library/scan"],
  startScan: [() => api.startScan(), "POST /api/library/scan"],
  getLibraryLayout: [() => api.getLibraryLayout(signal), "GET /api/library/layout"],
  getLibrarySettings: [() => api.getLibrarySettings(signal), "GET /api/library-settings"],
  updateLibrarySettings: [
    () => api.updateLibrarySettings(ANY_BODY),
    `PUT /api/library-settings ${ANY_BODY_SENT}`,
  ],
  getSubtitleSettings: [() => api.getSubtitleSettings(signal), "GET /api/subtitle-settings"],
  updateSubtitleSettings: [
    () => api.updateSubtitleSettings(ANY_BODY),
    `PUT /api/subtitle-settings ${ANY_BODY_SENT}`,
  ],
  testSubtitleSettings: [
    () => api.testSubtitleSettings(ANY_BODY),
    `POST /api/subtitle-settings/test ${ANY_BODY_SENT}`,
  ],
  getSubtitles: [() => api.getSubtitles(signal), "GET /api/subtitles"],

  getReconcileSettings: [() => api.getReconcileSettings(signal), "GET /api/reconcile-settings"],
  updateReconcileSettings: [
    () => api.updateReconcileSettings(ANY_BODY),
    `PUT /api/reconcile-settings ${ANY_BODY_SENT}`,
  ],
  getWebhooksSettings: [() => api.getWebhooksSettings(signal), "GET /api/webhooks-settings"],
  updateWebhooksSettings: [
    () => api.updateWebhooksSettings(ANY_BODY),
    `PUT /api/webhooks-settings ${ANY_BODY_SENT}`,
  ],
  getBrowseSettings: [() => api.getBrowseSettings(signal), "GET /api/browse-settings"],
  updateBrowseSettings: [
    () => api.updateBrowseSettings(ANY_BODY),
    `PUT /api/browse-settings ${ANY_BODY_SENT}`,
  ],
  listQualityProfiles: [() => api.listQualityProfiles(signal), "GET /api/quality-profiles"],
  createQualityProfile: [
    () => api.createQualityProfile(ANY_BODY),
    `POST /api/quality-profiles ${ANY_BODY_SENT}`,
  ],
  updateQualityProfile: [
    () => api.updateQualityProfile(7, ANY_BODY),
    `PUT /api/quality-profiles/7 ${ANY_BODY_SENT}`,
  ],
  deleteQualityProfile: [() => api.deleteQualityProfile(7), "DELETE /api/quality-profiles/7"],
  browseDir: [() => api.browseDir("/a b", signal), "GET /api/fs/browse?path=%2Fa+b"],

  listRequests: [
    () => api.listRequests("pending", signal),
    "GET /api/admin/requests?status=pending",
  ],
  approveRequest: [() => api.approveRequest(7), "POST /api/admin/requests/7/approve"],
  declineRequest: [
    () => api.declineRequest(7, ANY_BODY),
    `POST /api/admin/requests/7/decline ${ANY_BODY_SENT}`,
  ],
  listUsers: [() => api.listUsers(signal), "GET /api/users"],
  createUser: [() => api.createUser(ANY_BODY), `POST /api/users ${ANY_BODY_SENT}`],
  updateUser: [() => api.updateUser(7, ANY_BODY), `PATCH /api/users/7 ${ANY_BODY_SENT}`],
  deleteUser: [() => api.deleteUser(7, true), "DELETE /api/users/7?revoke_keys=true"],
  createUserKey: [() => api.createUserKey(7, ANY_BODY), `POST /api/users/7/keys ${ANY_BODY_SENT}`],
  listUserKeys: [() => api.listUserKeys(7, signal), "GET /api/users/7/keys"],
  revokeUserKey: [() => api.revokeUserKey(7, 15), "DELETE /api/users/7/keys/15"],

  listScanReview: [
    () => api.listScanReview({ limit: 50, offset: 0 }, signal),
    "GET /api/library/scan/review?limit=50&offset=0",
  ],
  applyScanReview: [
    () => api.applyScanReview(ANY_BODY),
    `POST /api/library/scan/review ${ANY_BODY_SENT}`,
  ],
  getScanReviewItem: [() => api.getScanReviewItem(7, signal), "GET /api/library/scan/review/7"],
  listScanReviewFiles: [
    () => api.listScanReviewFiles(7, signal),
    "GET /api/library/scan/review/7/files",
  ],
  searchScanReview: [
    () => api.searchScanReview(7, "x"),
    'POST /api/library/scan/review/7/search {"query":"x"}',
  ],
};

describe("the request each method makes", () => {
  it.each(Object.entries(REQUESTS))("%s", async (_method, request) => {
    await expectRequest(request);
  });

  it.each(
    Object.entries<ClientRequest>({
      listTitleDays: [
        () => api.listTitleDays({ show: undefined }, signal),
        "GET /api/activity/days",
      ],
      browseDir: [() => api.browseDir("", signal), "GET /api/fs/browse"],
      listRequests: [() => api.listRequests(undefined, signal), "GET /api/admin/requests"],
      deleteUser: [() => api.deleteUser(7), "DELETE /api/users/7"],
      listScanReview: [() => api.listScanReview(undefined, signal), "GET /api/library/scan/review"],
    }),
  )("leaves out what it was not given: %s", async (_method, request) => {
    await expectRequest(request);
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
