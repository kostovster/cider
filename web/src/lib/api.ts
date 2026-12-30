import type { components } from "@/types/api.gen";

import {
  fillPath,
  type Answer,
  type Method,
  type OptionsArgument,
  type PathOf,
  type RequestOptions,
} from "@/lib/apiCall";
import { csrfHeaders } from "@/lib/session";

type Schemas = components["schemas"];

export type Identity = Schemas["Identity"];
export type OperatorIdentity = Schemas["OperatorIdentity"];

/** The unified per-title library state served on every library view. */
export type LibraryState = Schemas["LibraryState"];
export type DeleteFileOutcome = Schemas["DeleteFileOutcome"];

export type HomeView = Schemas["HomeView"];
export type AttentionView = Schemas["AttentionView"];
export type MissingSetting = Schemas["MissingSetting"];
export type SittingOutSourceView = Schemas["SittingOutSourceView"];
export type LibraryMediaView = Schemas["LibraryMediaView"];
/** One title the library has under the words searched for, as its own list serves it. */
export type LibraryHitView = Schemas["LibraryHitView"];
export type DownloadsView = Schemas["DownloadsView"];
export type StuckGrabView = Schemas["StuckGrabView"];
export type TitleDayView = Schemas["TitleDayView"];
export type DayOutcomeView = Schemas["DayOutcomeView"];
/** Which days the history by title lists: every day when absent. */
export type DayShow = "imported" | "failed" | undefined;

/** One operator-inspectable download-blocklist entry. */
export type BlocklistEntryView = Schemas["BlocklistEntryView"];

export type ReleaseView = Schemas["ReleaseView"];
/**
 * A release search's ranked releases, the indexers that failed or timed out
 * and the sources that sat out.
 */
export type ReleaseSearchView = Schemas["ReleaseSearchView"];
export type IndexerFailureView = Schemas["IndexerFailureView"];
export type SkippedSourceView = Schemas["SkippedSourceView"];
export type SourceCauseView = Schemas["SourceCauseView"];
export type QueueItemView = Schemas["QueueItemView"];
export type QueueStateView = Schemas["QueueStateView"];
export type IndexerView = Schemas["IndexerView"];
export type AuthInput = Schemas["AuthInput"];
export type AuthUpdate = Schemas["AuthUpdate"];
export type CreateIndexerRequest = Schemas["CreateIndexerRequest"];
export type UpdateIndexerRequest = Schemas["UpdateIndexerRequest"];
export type DownloadClientView = Schemas["DownloadClientView"];
export type CreateDownloadClientRequest = Schemas["CreateDownloadClientRequest"];
export type UpdateDownloadClientRequest = Schemas["UpdateDownloadClientRequest"];
export type CleanupSettingsView = Schemas["CleanupSettingsView"];
type UpdateCleanupSettingsRequest = Schemas["UpdateCleanupSettingsRequest"];
export type CleanupRunView = Schemas["CleanupRunView"];
export type CleanupReport = Schemas["CleanupReport"];
type CleanupRunMode = Schemas["CleanupRunMode"];
export type ManualCleanupRun = Schemas["ManualCleanupRun"];
export type CleanupAccount = Schemas["CleanupAccount"];
export type DownloadSettingsView = Schemas["DownloadSettingsView"];
type UpdateDownloadSettingsRequest = Schemas["UpdateDownloadSettingsRequest"];
export type ApplyCutoffView = Schemas["ApplyCutoffView"];
export type LibrarySettingsView = Schemas["LibrarySettingsView"];
type UpdateLibrarySettingsRequest = Schemas["UpdateLibrarySettingsRequest"];
export type LibraryLayoutView = Schemas["LibraryLayoutView"];
export type StayReasonView = Schemas["StayReasonView"];
export type LeftOutReason = Schemas["LeftOutReason"];
export type SubtitleSettingsView = Schemas["SubtitleSettingsView"];
export type UpdateSubtitleSettingsRequest = Schemas["UpdateSubtitleSettingsRequest"];
export type SubtitleSample = Schemas["SubtitleSample"];
/** How far the library's videos have subtitles, and what is in the making. */
export type SubtitlesView = Schemas["SubtitlesView"];
export type SubtitleLanguageView = Schemas["SubtitleLanguageView"];
export type MetadataSettingsView = Schemas["MetadataSettingsView"];
export type UpdateMetadataSettingsRequest = Schemas["UpdateMetadataSettingsRequest"];
export type JellyfinSettingsView = Schemas["JellyfinSettingsView"];
export type UpdateJellyfinSettingsRequest = Schemas["UpdateJellyfinSettingsRequest"];
export type PlexSettingsView = Schemas["PlexSettingsView"];
export type UpdatePlexSettingsRequest = Schemas["UpdatePlexSettingsRequest"];
export type PlexSectionView = Schemas["PlexSectionView"];
export type SecurityStatusView = Schemas["SecurityStatusView"];
export type SetupStatusView = Schemas["SetupStatusView"];
export type ReconcileSettingsView = Schemas["ReconcileSettingsView"];
type UpdateReconcileSettingsRequest = Schemas["UpdateReconcileSettingsRequest"];
export type WebhooksSettingsView = Schemas["WebhooksSettingsView"];
type UpdateWebhooksSettingsRequest = Schemas["UpdateWebhooksSettingsRequest"];
export type BrowseSettingsView = Schemas["BrowseSettingsView"];
type UpdateBrowseSettingsRequest = Schemas["UpdateBrowseSettingsRequest"];
export type ProbeResult = Schemas["ProbeResult"];
type ProbeIndexerRequest = Schemas["ProbeIndexerRequest"];
type ProbeDownloadClientRequest = Schemas["ProbeDownloadClientRequest"];
export type SubscriberView = Schemas["SubscriberView"];

/** Why a movie, episode or album is or is not downloading, computed on read. */
export type AcquisitionStatusView = Schemas["AcquisitionStatusView"];
export type AcquisitionGate = Schemas["AcquisitionGate"];
export type SearchResultView = Schemas["SearchResultView"];
export type BlocklistedReleaseView = Schemas["BlocklistedReleaseView"];

/** The tally a `search-missing` auto-grab returns (movie / series / artist / album). */
export type SearchMissingView = Schemas["SearchMissingView"];
/** How far the search of every missing album has got: artists done of the total, their tally. */
export type MissingSearchProgress = Schemas["MissingSearchProgress"];

export type MovieView = Schemas["MovieView"];
export type MovieFileView = Schemas["MovieFileView"];
export type MovieHistoryView = Schemas["MovieHistoryView"];
export type MovieCandidateView = Schemas["MovieCandidateView"];
export type AddMovieRequest = Schemas["AddMovieRequest"];
type UpdateMovieRequest = Schemas["UpdateMovieRequest"];
export type RootFolderView = Schemas["RootFolderView"];
export type HardlinkStateView = Schemas["HardlinkStateView"];
export type RootFolderStateView = Schemas["RootFolderStateView"];
export type RootFolderHardlinkView = Schemas["RootFolderHardlinkView"];
export type CreateRootFolderRequest = Schemas["CreateRootFolderRequest"];
export type QualityProfileView = Schemas["QualityProfileView"];
export type QualityProfileRequest = Schemas["QualityProfileRequest"];

export type SeriesView = Schemas["SeriesView"];
export type SeriesAliasView = Schemas["SeriesAliasView"];
export type SeriesAliasInput = Schemas["SeriesAliasInput"];
type SetSeriesAliasesRequest = Schemas["SetSeriesAliasesRequest"];
export type SeriesDetailView = Schemas["SeriesDetailView"];
export type SeasonDetailView = Schemas["SeasonDetailView"];
export type EpisodeView = Schemas["EpisodeView"];
export type EpisodeFileView = Schemas["EpisodeFileView"];
export type SeriesOwnedFilesView = Schemas["SeriesOwnedFilesView"];
export type EpisodeHistoryView = Schemas["EpisodeHistoryView"];
export type SeriesCandidateView = Schemas["SeriesCandidateView"];
export type AddSeriesRequest = Schemas["AddSeriesRequest"];
export type SeasonMonitorInput = Schemas["SeasonMonitorInput"];
type GrabReleaseRequest = Schemas["GrabReleaseRequest"];
export type GrabSeriesRequest = Schemas["GrabSeriesRequest"];
export type SeriesRefreshView = Schemas["SeriesRefreshView"];

export type ArtistView = Schemas["ArtistView"];
export type ArtistDetailView = Schemas["ArtistDetailView"];
export type ArtistCandidateView = Schemas["ArtistCandidateView"];
export type AlbumCandidateView = Schemas["AlbumCandidateView"];
export type AlbumView = Schemas["AlbumView"];
export type AlbumListItemView = Schemas["AlbumListItemView"];
export type AlbumDetailView = Schemas["AlbumDetailView"];
export type AlbumRescanView = Schemas["AlbumRescanView"];
export type ManualImportDownloadView = Schemas["ManualImportDownloadView"];
export type ManualImportFileView = Schemas["ManualImportFileView"];
export type ManualImportRequest = Schemas["ManualImportRequest"];
export type ManualImportResultView = Schemas["ManualImportResultView"];
export type RefusalReasonView = Schemas["RefusalReasonView"];
export type ProposedByView = Schemas["ProposedByView"];
export type TrackView = Schemas["TrackView"];
export type TrackFileAggregateView = Schemas["TrackFileAggregateView"];
export type SetAlbumMonitoredRequest = Schemas["SetAlbumMonitoredRequest"];
export type SetTrackMonitoredRequest = Schemas["SetTrackMonitoredRequest"];
export type GrabAlbumRequest = Schemas["GrabAlbumRequest"];
export type TrackFileView = Schemas["TrackFileView"];
export type HistoryLineView = Schemas["HistoryLineView"];
export type FileNote = Schemas["FileNote"];
export type AddArtistRequest = Schemas["AddArtistRequest"];
export type AddArtistAlbumRequest = Schemas["AddArtistAlbumRequest"];
export type GetStudioAlbumsRequest = Schemas["GetStudioAlbumsRequest"];
export type UpdateArtistRequest = Schemas["UpdateArtistRequest"];
export type MetadataProfileView = Schemas["MetadataProfileView"];
export type MetadataProfileRequest = Schemas["MetadataProfileRequest"];

export type CalendarItemView = Schemas["CalendarItemView"];
/** The calendar items of one `kind`. */
export type CalendarItem<K extends CalendarItemView["kind"]> = Extract<
  CalendarItemView,
  { kind: K }
>;
export type CalendarTokenView = Schemas["CalendarTokenViewDto"];
export type CreatedCalendarToken = Schemas["CreatedCalendarToken"];
type CreateCalendarTokenRequest = Schemas["CreateCalendarTokenRequest"];

export type AdminRequestView = Schemas["AdminRequestView"];
export type RequestStatusView = Schemas["RequestStatusView"];
type DeclineRequestBody = Schemas["DeclineRequestBody"];

export type UserView = Schemas["UserView"];
type CreateUserRequest = Schemas["CreateUserRequest"];
type UpdateUserRequest = Schemas["UpdateUserRequest"];
type CreateKeyRequest = Schemas["CreateKeyRequest"];
export type ApiKeyView = Schemas["ApiKeyView"];
export type BootstrapStatus = Schemas["BootstrapStatus"];
type LoginRequest = Schemas["LoginRequest"];
type BootstrapRequest = Schemas["BootstrapRequest"];
export type ChangePasswordRequest = Schemas["ChangePasswordRequest"];
export type SessionView = Schemas["SessionView"];

/** Inclusive-start / exclusive-end window for `GET /api/calendar`, plus the monitored gate. */
export interface CalendarRange {
  start: string;
  end: string;
  monitored?: boolean | undefined;
}

/** A wait the server asked for, in whole seconds. */
export type WaitSecs = number & { readonly __brand: "WaitSecs" };

/** Thrown on any non-2xx response. Carries the server's error envelope. */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  /** Owned-key count from a `409` user-deletion-blocked envelope, else `undefined`. */
  readonly apiKeyCount?: number | undefined;
  /** The wait from a throttled sign-in's `429` envelope, else `undefined`. */
  readonly retryAfter?: WaitSecs | undefined;

  constructor(
    status: number,
    code: string,
    message: string,
    { apiKeyCount, retryAfter }: Pick<ApiError, "apiKeyCount" | "retryAfter"> = {},
  ) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.apiKeyCount = apiKeyCount;
    this.retryAfter = retryAfter;
  }
}

/** An error's message for the UI: the server's message for an `ApiError`, else `fallback`. */
export function errorMessage(error: unknown, fallback: string): string {
  return error instanceof ApiError ? error.message : fallback;
}

const NO_CONTENT = 204;
const UNAUTHORIZED = 401;
const NOT_FOUND = 404;
const CONFLICT = 409;
const SERVICE_UNAVAILABLE = 503;
const UNAVAILABLE_CODE = "unavailable";
const LOCAL_NETWORK_REFUSED_CODE = "local_network_refused";
const UPSTREAM_CODE = "upstream";

/** Whether `error` is the API's 404: the resource does not exist, so asking again cannot succeed. */
export function isNotFound(error: unknown): boolean {
  return error instanceof ApiError && error.status === NOT_FOUND;
}

/** Whether `error` is the API's 409: what was asked no longer fits what the server holds. */
export function isConflict(error: unknown): error is ApiError {
  return error instanceof ApiError && error.status === CONFLICT;
}

/**
 * Whether `error` is the API's `upstream` envelope: a service cider asked failed. Its message
 * never names the service, so the caller says which one it was.
 */
export function isUpstreamFailure(error: unknown): boolean {
  return error instanceof ApiError && error.code === UPSTREAM_CODE;
}

/**
 * Whether `error` is the API's 503 `unavailable` envelope: the library the route
 * reads is off. A 503 without that envelope (the request timeout, a proxy) is not.
 */
export function isLibraryOff(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    error.status === SERVICE_UNAVAILABLE &&
    error.code === UNAVAILABLE_CODE
  );
}

/** Whether `error` says that only the local-network switch keeps cider from the address. */
export function isLocalNetworkRefusal(error: unknown): boolean {
  return error instanceof ApiError && error.code === LOCAL_NETWORK_REFUSED_CODE;
}

type UnauthorizedHandler = () => void;
let unauthorizedHandler: UnauthorizedHandler | null = null;

/**
 * Register (or clear, with `null`) the global session-expiry handler. It is
 * invoked once per 401 on a data call so an expired cookie routes the operator
 * back to login instead of surfacing scattered per-page errors.
 */
export function setUnauthorizedHandler(handler: UnauthorizedHandler | null): void {
  unauthorizedHandler = handler;
}

// The guard's identity probe (`/api/me`) and the login / bootstrap forms handle their own 401s; if their 401 re-invoked the handler it would loop the guard's refetch.
const AUTH_SURFACE = ["/api/me", "/api/login", "/api/logout", "/api/bootstrap"];

function isAuthSurface(path: string): boolean {
  return AUTH_SURFACE.some((prefix) => path === prefix || path.startsWith(`${prefix}/`));
}

function buildUrl(path: string, query?: RequestOptions["query"]): string {
  const url = new URL(path, window.location.origin);
  if (query) {
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined && value !== "") {
        url.searchParams.set(key, String(value));
      }
    }
  }
  return url.toString();
}

async function toApiError(res: Response): Promise<ApiError> {
  let code = "error";
  let message = res.statusText || `request failed (${res.status})`;
  let apiKeyCount: number | undefined;
  let retryAfter: WaitSecs | undefined;
  try {
    const body: unknown = await res.json();
    if (typeof body === "object" && body !== null) {
      const envelope: {
        code?: unknown;
        message?: unknown;
        api_key_count?: unknown;
        retry_after_secs?: unknown;
      } = body;
      if (typeof envelope.message === "string" && envelope.message) {
        message = envelope.message;
      }
      if (typeof envelope.code === "string" && envelope.code) {
        code = envelope.code;
      }
      if (typeof envelope.api_key_count === "number") {
        apiKeyCount = envelope.api_key_count;
      }
      if (typeof envelope.retry_after_secs === "number") {
        // eslint-disable-next-line @typescript-eslint/consistent-type-assertions -- the one place a WaitSecs is made
        retryAfter = envelope.retry_after_secs as WaitSecs;
      }
    }
  } catch {
    // Non-JSON error body — keep the status-derived message.
  }
  return new ApiError(res.status, code, message, { apiKeyCount, retryAfter });
}

async function call<M extends Method, P extends PathOf<M>, Q>(
  method: M,
  template: P,
  ...[options]: OptionsArgument<M, P, Q>
): Promise<Answer<M, P>> {
  const { path: params, body, query, signal }: RequestOptions = options ?? {};
  const path = fillPath(template, params);
  // Session auth: the `cider_session` cookie rides `credentials: "include"`, and
  // mutations echo the readable `cider_csrf` token in `X-CSRF-Token`.
  const headers: Record<string, string> = { ...csrfHeaders(method) };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  const init: RequestInit = { method: method.toUpperCase(), headers, credentials: "include" };
  if (body !== undefined) {
    init.body = JSON.stringify(body);
  }
  if (signal) {
    init.signal = signal;
  }
  const res = await fetch(buildUrl(path, query), init);
  if (!res.ok) {
    if (res.status === UNAUTHORIZED && !isAuthSurface(path)) {
      unauthorizedHandler?.();
    }
    throw await toApiError(res);
  }
  // The session endpoints (login / logout / bootstrap / password change) answer
  // 200/201 with an empty body; treat any empty payload as `undefined` rather
  // than letting `res.json()` throw on the blank body.
  const text = res.status === NO_CONTENT ? "" : await res.text();
  // eslint-disable-next-line @typescript-eslint/consistent-type-assertions -- the type is generated from the server's own spec, and the browser holds nothing to check an answer with
  return (text === "" ? undefined : JSON.parse(text)) as Answer<M, P>;
}

/**
 * What the delete of one file is for: taking it from the library, or getting another
 * copy, which also takes it off the disk and blocks its release.
 */
export type FileDeletePurpose =
  | { readonly kind: "delete"; readonly fromDisk: boolean; readonly blocklist: boolean }
  | { readonly kind: "get_another" };

type ListedFile = Pick<MovieFileView, "id" | "path" | "size_bytes">;

// `path` and `size_bytes` echo the listed file: file ids are reused, and a copy that
// replaces a file can take its path too, so the server deletes only the row that still
// holds both and answers 404 otherwise.
function fileDeleteQuery(file: ListedFile, purpose: FileDeletePurpose) {
  return {
    path: file.path,
    size_bytes: file.size_bytes,
    ...(purpose.kind === "get_another"
      ? { get_another_copy: true }
      : { delete_from_disk: purpose.fromDisk, blocklist_release: purpose.blocklist }),
  };
}

export type ReviewPage = Schemas["ReviewPage"];
export type ReviewItemView = Schemas["ReviewItemView"];
export type ReviewDecisionRequest = Schemas["ReviewDecisionRequest"];
export type ReviewDecisionView = Schemas["ReviewDecisionView"];
export type ReviewRefusalView = Schemas["ReviewRefusalView"];
export type ReviewFilesView = Schemas["ReviewFilesView"];
export type ReviewFileView = Schemas["ReviewFileView"];
export type FileTagsView = Schemas["FileTagsView"];
export type MatchWhy = Schemas["MatchWhy"];
export type AlbumAdoption = Schemas["AlbumAdoption"];
export type ScanStatusView = Schemas["ScanStatusView"];
export type ScanRootView = Schemas["ScanRootView"];
export type NamingView = Schemas["NamingView"];

export const api = {
  /**
   * Resolve the identity behind the current session (or api key). A 401 (thrown
   * as ApiError) means the caller is unauthenticated.
   */
  getMe(signal?: AbortSignal) {
    return call("get", "/api/me", { signal });
  },

  /** Verify a username + password; on success the server sets the session cookies. */
  login(body: LoginRequest) {
    return call("post", "/api/login", { body });
  },
  /** Revoke the current session and clear its cookies. */
  logout() {
    return call("post", "/api/logout");
  },
  /** Whether first-run admin bootstrap is still open (no credentialed admin yet). */
  bootstrapStatus(signal?: AbortSignal) {
    return call("get", "/api/bootstrap/status", { signal });
  },
  /** Create the first admin (one-time token) and auto-log-in on success. */
  bootstrap(body: BootstrapRequest) {
    return call("post", "/api/bootstrap", { body });
  },
  /** Change the signed-in operator's password; revokes every session server-side. */
  changePassword(body: ChangePasswordRequest) {
    return call("post", "/api/me/password", { body });
  },
  /** The signed-in account's live sessions, the current one first. */
  listMySessions(signal?: AbortSignal) {
    return call("get", "/api/me/sessions", { signal });
  },
  /** Ends every session of the account but the current one. */
  signOutMyOtherSessions() {
    return call("post", "/api/me/sessions/sign-out-others");
  },

  getHome(signal?: AbortSignal) {
    return call("get", "/api/home", { signal });
  },
  getDownloads(signal?: AbortSignal) {
    return call("get", "/api/downloads", { signal });
  },
  /** One newest-first page of the history by title and day, narrowed to `show`; every day without it. */
  listTitleDays(
    params: { cursor?: string | undefined; limit?: number; show: DayShow },
    signal?: AbortSignal,
  ) {
    return call("get", "/api/activity/days", { query: params, signal });
  },

  pauseQueueItem(id: string) {
    return call("post", "/api/queue/{id}/pause", { path: { id } });
  },
  resumeQueueItem(id: string) {
    return call("post", "/api/queue/{id}/resume", { path: { id } });
  },
  removeQueueItem(id: string, deleteFiles: boolean) {
    return call("delete", "/api/queue/{id}", {
      path: { id },
      query: { delete_files: deleteFiles },
    });
  },

  /** List every blocklisted release, most recently blocklisted first. */
  listBlocklist(signal?: AbortSignal) {
    return call("get", "/api/blocklist", { signal });
  },
  /** Clear one blocklist entry so a later search can re-acquire the release; 404 if absent. */
  deleteBlocklist(releaseId: string) {
    return call("delete", "/api/blocklist/{release_id}", { path: { release_id: releaseId } });
  },

  listIndexers(signal?: AbortSignal) {
    return call("get", "/api/indexers", { signal });
  },
  createIndexer(body: CreateIndexerRequest) {
    return call("post", "/api/indexers", { body });
  },
  updateIndexer(id: number, body: UpdateIndexerRequest) {
    return call("patch", "/api/indexers/{id}", { path: { id }, body });
  },
  deleteIndexer(id: number) {
    return call("delete", "/api/indexers/{id}", { path: { id } });
  },
  testIndexer(id: number) {
    return call("post", "/api/indexers/{id}/test", { path: { id } });
  },
  probeIndexer(body: ProbeIndexerRequest) {
    return call("post", "/api/indexers/test", { body });
  },

  listDownloadClients(signal?: AbortSignal) {
    return call("get", "/api/download-clients", { signal });
  },
  createDownloadClient(body: CreateDownloadClientRequest) {
    return call("post", "/api/download-clients", { body });
  },
  updateDownloadClient(id: number, body: UpdateDownloadClientRequest) {
    return call("patch", "/api/download-clients/{id}", { path: { id }, body });
  },
  deleteDownloadClient(id: number) {
    return call("delete", "/api/download-clients/{id}", { path: { id } });
  },
  testDownloadClient(id: number) {
    return call("post", "/api/download-clients/{id}/test", { path: { id } });
  },
  probeDownloadClient(body: ProbeDownloadClientRequest) {
    return call("post", "/api/download-clients/test", { body });
  },

  listWebhooks(signal?: AbortSignal) {
    return call("get", "/api/webhooks", { signal });
  },

  /** The library's own titles named by `query`, best match first, a few of each kind. */
  searchLibrary(query: string, signal?: AbortSignal) {
    return call("get", "/api/library/search", { query: { q: query }, signal });
  },

  listMovies(signal?: AbortSignal) {
    return call("get", "/api/movies", { signal });
  },
  addMovie(body: AddMovieRequest) {
    return call("post", "/api/movies", { body });
  },
  getMovie(id: number, signal?: AbortSignal) {
    return call("get", "/api/movies/{id}", { path: { id }, signal });
  },
  updateMovie(id: number, body: UpdateMovieRequest) {
    return call("patch", "/api/movies/{id}", { path: { id }, body });
  },
  deleteMovie(id: number, deleteFiles: boolean) {
    return call("delete", "/api/movies/{id}", {
      path: { id },
      query: { delete_files: deleteFiles },
    });
  },
  movieHistory(id: number, signal?: AbortSignal) {
    return call("get", "/api/movies/{id}/history", { path: { id }, signal });
  },
  movieAcquisition(id: number, signal?: AbortSignal) {
    return call("get", "/api/movies/{id}/acquisition", { path: { id }, signal });
  },
  searchMovie(id: number) {
    return call("post", "/api/movies/{id}/search", { path: { id } });
  },
  grabMovie(id: number, body: GrabReleaseRequest) {
    return call("post", "/api/movies/{id}/grab", { path: { id }, body });
  },
  searchMissingMovie(id: number) {
    return call("post", "/api/movies/{id}/search-missing", { path: { id } });
  },
  refreshMovie(id: number) {
    return call("post", "/api/movies/{id}/refresh", { path: { id } });
  },
  listMovieFiles(id: number, signal?: AbortSignal) {
    return call("get", "/api/movies/{id}/files", { path: { id }, signal });
  },
  deleteMovieFile(id: number, file: ListedFile, purpose: FileDeletePurpose) {
    return call("delete", "/api/movies/{id}/files/{file_id}", {
      path: { id, file_id: file.id },
      query: fileDeleteQuery(file, purpose),
    });
  },
  lookupMovies(query: string, signal?: AbortSignal) {
    return call("get", "/api/movies/lookup", { query: { query }, signal });
  },

  listSeries(signal?: AbortSignal) {
    return call("get", "/api/series", { signal });
  },
  addSeries(body: AddSeriesRequest) {
    return call("post", "/api/series", { body });
  },
  getSeries(id: number, signal?: AbortSignal) {
    return call("get", "/api/series/{id}", { path: { id }, signal });
  },
  deleteSeries(id: number, deleteFiles: boolean) {
    return call("delete", "/api/series/{id}", {
      path: { id },
      query: { delete_files: deleteFiles },
    });
  },
  setSeriesAliases(id: number, body: SetSeriesAliasesRequest) {
    return call("put", "/api/series/{id}/aliases", { path: { id }, body });
  },
  listEpisodes(id: number, signal?: AbortSignal) {
    return call("get", "/api/series/{id}/episodes", { path: { id }, signal });
  },
  setNewSeasonsMonitored(id: number, monitored: boolean) {
    return call("patch", "/api/series/{id}", { path: { id }, body: { new_seasons: monitored } });
  },
  setSeasonMonitored(id: number, number: number, monitored: boolean) {
    return call("patch", "/api/series/{id}/seasons/{number}", {
      path: { id, number },
      body: { monitored },
    });
  },
  setEpisodeMonitored(id: number, episodeId: number, monitored: boolean) {
    return call("patch", "/api/series/{id}/episodes/{episode_id}", {
      path: { id, episode_id: episodeId },
      body: { monitored },
    });
  },
  searchSeries(id: number) {
    return call("post", "/api/series/{id}/search", { path: { id } });
  },
  searchMissingSeries(id: number) {
    return call("post", "/api/series/{id}/search-missing", { path: { id } });
  },
  refreshSeries(id: number) {
    return call("post", "/api/series/{id}/refresh", { path: { id } });
  },
  searchSeason(id: number, number: number) {
    return call("post", "/api/series/{id}/seasons/{number}/search", { path: { id, number } });
  },
  searchEpisode(id: number, episodeId: number) {
    return call("post", "/api/series/{id}/episodes/{episode_id}/search", {
      path: { id, episode_id: episodeId },
    });
  },
  grabSeries(id: number, body: GrabSeriesRequest) {
    return call("post", "/api/series/{id}/grab", { path: { id }, body });
  },
  grabSeason(id: number, number: number, body: GrabSeriesRequest) {
    return call("post", "/api/series/{id}/seasons/{number}/grab", { path: { id, number }, body });
  },
  grabEpisode(id: number, episodeId: number, body: GrabSeriesRequest) {
    return call("post", "/api/series/{id}/episodes/{episode_id}/grab", {
      path: { id, episode_id: episodeId },
      body,
    });
  },
  seriesOwnedFiles(id: number, signal?: AbortSignal) {
    return call("get", "/api/series/{id}/owned-files", { path: { id }, signal });
  },
  seriesHistory(id: number, signal?: AbortSignal) {
    return call("get", "/api/series/{id}/history", { path: { id }, signal });
  },
  listEpisodeFiles(id: number, episodeId: number, signal?: AbortSignal) {
    return call("get", "/api/series/{id}/episodes/{episode_id}/files", {
      path: { id, episode_id: episodeId },
      signal,
    });
  },
  deleteEpisodeFile(id: number, episodeId: number, file: ListedFile, purpose: FileDeletePurpose) {
    return call("delete", "/api/series/{id}/episodes/{episode_id}/files/{file_id}", {
      path: { id, episode_id: episodeId, file_id: file.id },
      query: fileDeleteQuery(file, purpose),
    });
  },
  lookupSeries(query: string, signal?: AbortSignal) {
    return call("get", "/api/series/lookup", { query: { query }, signal });
  },

  listArtists(signal?: AbortSignal) {
    return call("get", "/api/artists", { signal });
  },
  addArtist(body: AddArtistRequest) {
    return call("post", "/api/artists", { body });
  },
  addArtistAlbum(id: number, body: AddArtistAlbumRequest) {
    return call("post", "/api/artists/{id}/albums", { path: { id }, body });
  },
  getStudioAlbums(artistId: number, body: GetStudioAlbumsRequest) {
    return call("post", "/api/artists/{id}/studio-albums", { path: { id: artistId }, body });
  },
  getArtist(id: number, signal?: AbortSignal) {
    return call("get", "/api/artists/{id}", { path: { id }, signal });
  },
  updateArtist(id: number, body: UpdateArtistRequest) {
    return call("patch", "/api/artists/{id}", { path: { id }, body });
  },
  deleteArtist(id: number, deleteFiles: boolean) {
    return call("delete", "/api/artists/{id}", {
      path: { id },
      query: { delete_files: deleteFiles },
    });
  },
  searchMissingArtist(id: number) {
    return call("post", "/api/artists/{id}/search-missing", { path: { id } });
  },
  searchAlbum(id: number, albumId: number) {
    return call("post", "/api/artists/{id}/albums/{album_id}/search", {
      path: { id, album_id: albumId },
    });
  },
  grabAlbum(id: number, albumId: number, body: GrabAlbumRequest) {
    return call("post", "/api/artists/{id}/albums/{album_id}/grab", {
      path: { id, album_id: albumId },
      body,
    });
  },
  setAlbumMonitored(id: number, albumId: number, monitored: boolean) {
    return call("patch", "/api/artists/{id}/albums/{album_id}", {
      path: { id, album_id: albumId },
      body: { monitored },
    });
  },
  setTrackMonitored(id: number, albumId: number, trackId: number, monitored: boolean) {
    return call("patch", "/api/artists/{id}/albums/{album_id}/tracks/{track_id}", {
      path: { id, album_id: albumId, track_id: trackId },
      body: { monitored },
    });
  },
  searchMissingAlbum(id: number) {
    return call("post", "/api/albums/{id}/search-missing", { path: { id } });
  },
  /** Start the server's search of every missing album; its progress arrives on `/ws`. */
  searchAllMissingAlbums() {
    return call("post", "/api/albums/search-missing");
  },
  getAlbum(id: number, signal?: AbortSignal) {
    return call("get", "/api/albums/{id}", { path: { id }, signal });
  },
  deleteAlbum(id: number, deleteFiles: boolean) {
    return call("delete", "/api/albums/{id}", {
      path: { id },
      query: { delete_files: deleteFiles },
    });
  },
  refreshAlbum(id: number) {
    return call("post", "/api/albums/{id}/refresh", { path: { id } });
  },
  albumAcquisition(albumId: number, signal?: AbortSignal) {
    return call("get", "/api/albums/{id}/acquisition", { path: { id: albumId }, signal });
  },
  manualImportDownloads(albumId: number, signal?: AbortSignal) {
    return call("get", "/api/albums/{id}/manual-import", { path: { id: albumId }, signal });
  },
  manualImportFiles(albumId: number, grabId: number, signal?: AbortSignal) {
    return call("get", "/api/albums/{id}/manual-import/{grab_id}", {
      path: { id: albumId, grab_id: grabId },
      signal,
    });
  },
  manualImport(albumId: number, grabId: number, body: ManualImportRequest) {
    return call("post", "/api/albums/{id}/manual-import/{grab_id}", {
      path: { id: albumId, grab_id: grabId },
      body,
    });
  },
  listAlbumFiles(albumId: number, signal?: AbortSignal) {
    return call("get", "/api/albums/{album_id}/files", { path: { album_id: albumId }, signal });
  },
  deleteAlbumFile(albumId: number, file: ListedFile, purpose: FileDeletePurpose) {
    return call("delete", "/api/albums/{album_id}/files/{file_id}", {
      path: { album_id: albumId, file_id: file.id },
      query: fileDeleteQuery(file, purpose),
    });
  },
  lookupArtists(query: string, signal?: AbortSignal) {
    return call("get", "/api/artists/lookup", { query: { query }, signal });
  },
  lookupAlbums(query: string, signal?: AbortSignal) {
    return call("get", "/api/albums/lookup", { query: { query }, signal });
  },

  listMetadataProfiles(signal?: AbortSignal) {
    return call("get", "/api/metadata-profiles", { signal });
  },
  createMetadataProfile(body: MetadataProfileRequest) {
    return call("post", "/api/metadata-profiles", { body });
  },
  updateMetadataProfile(id: number, body: MetadataProfileRequest) {
    return call("patch", "/api/metadata-profiles/{id}", { path: { id }, body });
  },
  deleteMetadataProfile(id: number) {
    return call("delete", "/api/metadata-profiles/{id}", { path: { id } });
  },

  calendar(range: CalendarRange, signal?: AbortSignal) {
    return call("get", "/api/calendar", { query: range, signal });
  },
  listCalendarTokens(signal?: AbortSignal) {
    return call("get", "/api/calendar/tokens", { signal });
  },
  createCalendarToken(body: CreateCalendarTokenRequest) {
    return call("post", "/api/calendar/tokens", { body });
  },
  revokeCalendarToken(id: number) {
    return call("delete", "/api/calendar/tokens/{id}", { path: { id } });
  },

  listRootFolders(signal?: AbortSignal) {
    return call("get", "/api/root-folders", { signal });
  },
  createRootFolder(body: CreateRootFolderRequest) {
    return call("post", "/api/root-folders", { body });
  },
  deleteRootFolder(id: number) {
    return call("delete", "/api/root-folders/{id}", { path: { id } });
  },
  acceptRootFolderCopies(id: number) {
    return call("post", "/api/root-folders/{id}/accept-copies", { path: { id } });
  },

  getCleanupSettings(signal?: AbortSignal) {
    return call("get", "/api/cleanup", { signal });
  },
  updateCleanupSettings(body: UpdateCleanupSettingsRequest) {
    return call("put", "/api/cleanup", { body });
  },
  listCleanupRuns(signal?: AbortSignal) {
    return call("get", "/api/cleanup/runs", { signal });
  },
  getManualCleanupRun(signal?: AbortSignal) {
    return call("get", "/api/cleanup/run", { signal });
  },
  startCleanup(mode: CleanupRunMode) {
    return call("post", "/api/cleanup/run", { query: { mode } });
  },
  listCleanupAccounts(signal?: AbortSignal) {
    return call("get", "/api/cleanup/accounts", { signal });
  },

  getDownloadSettings(signal?: AbortSignal) {
    return call("get", "/api/download-settings", { signal });
  },
  updateDownloadSettings(body: UpdateDownloadSettingsRequest) {
    return call("put", "/api/download-settings", { body });
  },
  /** With `dryRun`, counts what applying the cutoff would unmonitor and changes nothing. */
  applyCutoff({ dryRun }: { dryRun: boolean }) {
    return call("post", "/api/download-settings/apply-cutoff", { query: { dry_run: dryRun } });
  },

  getVersion(signal?: AbortSignal) {
    return call("get", "/api/version", { signal });
  },
  /** Whether cider is up, with the id of the running process. */
  getReady(signal?: AbortSignal) {
    return call("get", "/ready", { signal });
  },

  getMetadataSettings(signal?: AbortSignal) {
    return call("get", "/api/metadata-settings", { signal });
  },
  updateMetadataSettings(body: UpdateMetadataSettingsRequest) {
    return call("put", "/api/metadata-settings", { body });
  },
  testMetadataSettings(body: UpdateMetadataSettingsRequest) {
    return call("post", "/api/metadata-settings/test", { body });
  },

  getPlexSettings(signal?: AbortSignal) {
    return call("get", "/api/plex-settings", { signal });
  },
  updatePlexSettings(body: UpdatePlexSettingsRequest) {
    return call("put", "/api/plex-settings", { body });
  },
  testPlexSettings(body: UpdatePlexSettingsRequest) {
    return call("post", "/api/plex-settings/test", { body });
  },
  plexSections(body: UpdatePlexSettingsRequest) {
    return call("post", "/api/plex-settings/sections", { body });
  },

  getJellyfinSettings(signal?: AbortSignal) {
    return call("get", "/api/jellyfin-settings", { signal });
  },
  updateJellyfinSettings(body: UpdateJellyfinSettingsRequest) {
    return call("put", "/api/jellyfin-settings", { body });
  },
  testJellyfinSettings(body: UpdateJellyfinSettingsRequest) {
    return call("post", "/api/jellyfin-settings/test", { body });
  },

  getSecurityStatus(signal?: AbortSignal) {
    return call("get", "/api/security-status", { signal });
  },

  getSetupStatus(signal?: AbortSignal) {
    return call("get", "/api/setup/status", { signal });
  },
  completeSetup() {
    return call("put", "/api/setup/status");
  },

  /** Read the current first-run library-scan status + counters. */
  scanStatus(signal?: AbortSignal) {
    return call("get", "/api/library/scan", { signal });
  },
  /** Start a scan; single-flight, so a re-trigger while one runs throws a 409 ApiError. */
  startScan() {
    return call("post", "/api/library/scan");
  },
  /** What a tidy-up of the music folders would do; it changes nothing and can take seconds. */
  getLibraryLayout(signal?: AbortSignal) {
    return call("get", "/api/library/layout", { signal });
  },
  getLibrarySettings(signal?: AbortSignal) {
    return call("get", "/api/library-settings", { signal });
  },
  updateLibrarySettings(body: UpdateLibrarySettingsRequest) {
    return call("put", "/api/library-settings", { body });
  },

  getSubtitleSettings(signal?: AbortSignal) {
    return call("get", "/api/subtitle-settings", { signal });
  },
  updateSubtitleSettings(body: UpdateSubtitleSettingsRequest) {
    return call("put", "/api/subtitle-settings", { body });
  },
  testSubtitleSettings(body: UpdateSubtitleSettingsRequest) {
    return call("post", "/api/subtitle-settings/test", { body });
  },
  /** Reads how far the subtitles are; it also has cider look at the videos it has not seen yet. */
  getSubtitles(signal?: AbortSignal) {
    return call("get", "/api/subtitles", { signal });
  },

  getReconcileSettings(signal?: AbortSignal) {
    return call("get", "/api/reconcile-settings", { signal });
  },
  updateReconcileSettings(body: UpdateReconcileSettingsRequest) {
    return call("put", "/api/reconcile-settings", { body });
  },

  getWebhooksSettings(signal?: AbortSignal) {
    return call("get", "/api/webhooks-settings", { signal });
  },
  updateWebhooksSettings(body: UpdateWebhooksSettingsRequest) {
    return call("put", "/api/webhooks-settings", { body });
  },

  getBrowseSettings(signal?: AbortSignal) {
    return call("get", "/api/browse-settings", { signal });
  },
  updateBrowseSettings(body: UpdateBrowseSettingsRequest) {
    return call("put", "/api/browse-settings", { body });
  },

  listQualityProfiles(signal?: AbortSignal) {
    return call("get", "/api/quality-profiles", { signal });
  },
  createQualityProfile(body: QualityProfileRequest) {
    return call("post", "/api/quality-profiles", { body });
  },
  updateQualityProfile(id: number, body: QualityProfileRequest) {
    return call("put", "/api/quality-profiles/{id}", { path: { id }, body });
  },
  deleteQualityProfile(id: number) {
    return call("delete", "/api/quality-profiles/{id}", { path: { id } });
  },

  browseDir(path: string, signal?: AbortSignal) {
    return call("get", "/api/fs/browse", { query: { path }, signal });
  },

  listRequests(status?: RequestStatusView, signal?: AbortSignal) {
    return call("get", "/api/admin/requests", { query: { status }, signal });
  },
  approveRequest(id: number) {
    return call("post", "/api/admin/requests/{id}/approve", { path: { id } });
  },
  declineRequest(id: number, body: DeclineRequestBody) {
    return call("post", "/api/admin/requests/{id}/decline", { path: { id }, body });
  },
  listUsers(signal?: AbortSignal) {
    return call("get", "/api/users", { signal });
  },
  createUser(body: CreateUserRequest) {
    return call("post", "/api/users", { body });
  },
  updateUser(id: number, body: UpdateUserRequest) {
    return call("patch", "/api/users/{id}", { path: { id }, body });
  },
  deleteUser(id: number, revokeKeys = false) {
    return call("delete", "/api/users/{id}", {
      path: { id },
      query: { revoke_keys: revokeKeys || undefined },
    });
  },
  createUserKey(id: number, body: CreateKeyRequest) {
    return call("post", "/api/users/{id}/keys", { path: { id }, body });
  },
  listUserKeys(id: number, signal?: AbortSignal) {
    return call("get", "/api/users/{id}/keys", { path: { id }, signal });
  },
  revokeUserKey(id: number, keyId: number) {
    return call("delete", "/api/users/{id}/keys/{key_id}", { path: { id, key_id: keyId } });
  },

  /** A bounded page of the scan review queue. */
  listScanReview(params: { limit?: number; offset?: number } = {}, signal?: AbortSignal) {
    return call("get", "/api/library/scan/review", { query: params, signal });
  },
  /** Apply one review decision: adopt a picked candidate, or skip the unit. */
  applyScanReview(body: ReviewDecisionRequest) {
    return call("post", "/api/library/scan/review", { body });
  },
  /** One pending review row, as the queue lists it; a decided row answers `409`. */
  getScanReviewItem(id: number, signal?: AbortSignal) {
    return call("get", "/api/library/scan/review/{id}", { path: { id }, signal });
  },
  /** The files of one review row's folder, by name, with their tags and causes. */
  listScanReviewFiles(id: number, signal?: AbortSignal) {
    return call("get", "/api/library/scan/review/{id}/files", { path: { id }, signal });
  },
  /** Search another title for one pending review row; answers the row with the new candidates. */
  searchScanReview(id: number, query: string) {
    return call("post", "/api/library/scan/review/{id}/search", { path: { id }, body: { query } });
  },
};
