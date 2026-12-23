import type { components } from "@/types/api.gen";

import type { PlexLinkView } from "@/lib/plexLink";
import { csrfHeaders } from "@/lib/session";
import { TITLE_SEGMENTS, type TitleKind } from "@/lib/titlePath";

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
type TitleDaysPage = Schemas["TitleDaysPage"];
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
type GrabAck = Schemas["GrabAck"];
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
export type MetadataSettingsView = Schemas["MetadataSettingsView"];
export type UpdateMetadataSettingsRequest = Schemas["UpdateMetadataSettingsRequest"];
export type JellyfinSettingsView = Schemas["JellyfinSettingsView"];
export type UpdateJellyfinSettingsRequest = Schemas["UpdateJellyfinSettingsRequest"];
export type PlexSettingsView = Schemas["PlexSettingsView"];
type ReadyResponse = Schemas["ReadyResponse"];
type VersionResponse = Schemas["VersionResponse"];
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
type DirEntryView = Schemas["DirEntryView"];

export type SeriesView = Schemas["SeriesView"];
export type SeriesAliasView = Schemas["SeriesAliasView"];
export type SeriesAliasInput = Schemas["SeriesAliasInput"];
type SetSeriesAliasesRequest = Schemas["SetSeriesAliasesRequest"];
export type SeriesDetailView = Schemas["SeriesDetailView"];
export type SeasonDetailView = Schemas["SeasonDetailView"];
type SeasonView = Schemas["SeasonView"];
export type EpisodeView = Schemas["EpisodeView"];
export type EpisodeFileView = Schemas["EpisodeFileView"];
export type SeriesOwnedFilesView = Schemas["SeriesOwnedFilesView"];
export type EpisodeHistoryView = Schemas["EpisodeHistoryView"];
export type SeriesCandidateView = Schemas["SeriesCandidateView"];
export type AddSeriesRequest = Schemas["AddSeriesRequest"];
export type SeasonMonitorInput = Schemas["SeasonMonitorInput"];
type GrabReleaseRequest = Schemas["GrabReleaseRequest"];
type MovieGrabAck = Schemas["MovieGrabAck"];
export type GrabSeriesRequest = Schemas["GrabSeriesRequest"];
type SeriesGrabAck = Schemas["SeriesGrabAck"];
export type SeriesRefreshView = Schemas["SeriesRefreshView"];

export type ArtistView = Schemas["ArtistView"];
export type ArtistDetailView = Schemas["ArtistDetailView"];
export type ArtistCandidateView = Schemas["ArtistCandidateView"];
export type AlbumCandidateView = Schemas["AlbumCandidateView"];
export type AlbumView = Schemas["AlbumView"];
export type AlbumListItemView = Schemas["AlbumListItemView"];
export type AlbumDetailView = Schemas["AlbumDetailView"];
export type AlbumRescanView = Schemas["AlbumRescanView"];
type StudioAlbumsView = Schemas["StudioAlbumsView"];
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
type DeclineRequestBody = Schemas["DeclineRequestBody"];

export type UserView = Schemas["UserView"];
type CreateUserRequest = Schemas["CreateUserRequest"];
type UpdateUserRequest = Schemas["UpdateUserRequest"];
type CreateKeyRequest = Schemas["CreateKeyRequest"];
type CreatedKey = Schemas["CreatedKey"];
export type ApiKeyView = Schemas["ApiKeyView"];
export type BootstrapStatus = Schemas["BootstrapStatus"];
type LoginRequest = Schemas["LoginRequest"];
type BootstrapRequest = Schemas["BootstrapRequest"];
export type ChangePasswordRequest = Schemas["ChangePasswordRequest"];
export type SessionView = Schemas["SessionView"];

/** Query filters for `GET /api/movies`. Availability + sort are applied client-side. */
export interface MovieListFilters {
  monitored?: boolean | undefined;
  root_folder_id?: number | undefined;
  quality_profile_id?: number | undefined;
  year_min?: number | undefined;
  year_max?: number | undefined;
}

/** Query filters for `GET /api/series`. Sort is applied client-side. */
export interface SeriesListFilters {
  monitored?: boolean | undefined;
  root_folder_id?: number | undefined;
  quality_profile_id?: number | undefined;
  status?: string | undefined;
}

/** Query filters for `GET /api/artists`. Sort is applied client-side. */
export interface ArtistListFilters {
  monitored?: boolean | undefined;
  metadata_profile?: number | undefined;
  root_folder?: number | undefined;
}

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

type QueryValue = string | number | boolean | undefined | null;

interface RequestOptions {
  method?: string | undefined;
  body?: unknown;
  query?: Record<string, QueryValue> | undefined;
  signal?: AbortSignal | undefined;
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

function buildUrl(path: string, query?: Record<string, QueryValue>): string {
  const url = new URL(path, window.location.origin);
  if (query) {
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined && value !== null && value !== "") {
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
      const envelope = body as {
        code?: unknown;
        message?: unknown;
        api_key_count?: unknown;
        retry_after_secs?: unknown;
      };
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
        retryAfter = envelope.retry_after_secs as WaitSecs;
      }
    }
  } catch {
    // Non-JSON error body — keep the status-derived message.
  }
  return new ApiError(res.status, code, message, { apiKeyCount, retryAfter });
}

async function request<T>(path: string, opts: RequestOptions = {}): Promise<T> {
  const { method = "GET", body, query, signal } = opts;
  // Session auth: the `cider_session` cookie rides `credentials: "include"`, and
  // mutations echo the readable `cider_csrf` token in `X-CSRF-Token`.
  const headers: Record<string, string> = { ...csrfHeaders(method) };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  const init: RequestInit = { method, headers, credentials: "include" };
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
  if (res.status === NO_CONTENT) {
    return undefined as T;
  }
  // The session endpoints (login / logout / bootstrap / password change) answer
  // 200/201 with an empty body; treat any empty payload as `undefined` rather
  // than letting `res.json()` throw on the blank body.
  const text = await res.text();
  return (text === "" ? undefined : JSON.parse(text)) as T;
}

function get<T>(
  path: string,
  signal?: AbortSignal,
  query?: Record<string, QueryValue>,
): Promise<T> {
  return request<T>(path, { query, signal });
}

function post<T>(path: string, body?: unknown, query?: Record<string, QueryValue>): Promise<T> {
  return request<T>(path, { method: "POST", body, query });
}

function put<T>(path: string, body?: unknown): Promise<T> {
  return request<T>(path, { method: "PUT", body });
}

function patch<T>(path: string, body: unknown): Promise<T> {
  return request<T>(path, { method: "PATCH", body });
}

function del<T>(path: string, query?: Record<string, QueryValue>): Promise<T> {
  return request<T>(path, { method: "DELETE", query });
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
function fileDeleteQuery(file: ListedFile, purpose: FileDeletePurpose): Record<string, QueryValue> {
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

export const api = {
  /**
   * Resolve the identity behind the current session (or api key). A 401 (thrown
   * as ApiError) means the caller is unauthenticated.
   */
  getMe(signal?: AbortSignal): Promise<Identity> {
    return get<Identity>("/api/me", signal);
  },

  /** Verify a username + password; on success the server sets the session cookies. */
  login(body: LoginRequest): Promise<void> {
    return post<void>("/api/login", body);
  },
  /** Revoke the current session and clear its cookies. */
  logout(): Promise<void> {
    return post<void>("/api/logout");
  },
  /** Whether first-run admin bootstrap is still open (no credentialed admin yet). */
  bootstrapStatus(signal?: AbortSignal): Promise<BootstrapStatus> {
    return get<BootstrapStatus>("/api/bootstrap/status", signal);
  },
  /** Create the first admin (one-time token) and auto-log-in on success. */
  bootstrap(body: BootstrapRequest): Promise<void> {
    return post<void>("/api/bootstrap", body);
  },
  /** Change the signed-in operator's password; revokes every session server-side. */
  changePassword(body: ChangePasswordRequest): Promise<void> {
    return post<void>("/api/me/password", body);
  },
  /** The signed-in account's live sessions, the current one first. */
  listMySessions(signal?: AbortSignal): Promise<SessionView[]> {
    return get<SessionView[]>("/api/me/sessions", signal);
  },
  /** Ends every session of the account but the current one. */
  signOutMyOtherSessions(): Promise<void> {
    return post<void>("/api/me/sessions/sign-out-others");
  },

  getHome(signal?: AbortSignal): Promise<HomeView> {
    return get<HomeView>("/api/home", signal);
  },
  getDownloads(signal?: AbortSignal): Promise<DownloadsView> {
    return get<DownloadsView>("/api/downloads", signal);
  },
  /** One newest-first page of the history by title and day, narrowed to `show`; every day without it. */
  listTitleDays(
    params: { cursor?: string | undefined; limit?: number; show: DayShow },
    signal?: AbortSignal,
  ): Promise<TitleDaysPage> {
    return get<TitleDaysPage>("/api/activity/days", signal, params);
  },

  pauseQueueItem(id: string): Promise<void> {
    return post<void>(`/api/queue/${encodeURIComponent(id)}/pause`);
  },
  resumeQueueItem(id: string): Promise<void> {
    return post<void>(`/api/queue/${encodeURIComponent(id)}/resume`);
  },
  removeQueueItem(id: string, deleteFiles: boolean): Promise<void> {
    return del<void>(`/api/queue/${encodeURIComponent(id)}`, { delete_files: deleteFiles });
  },

  /** List every blocklisted release, most recently blocklisted first. */
  listBlocklist(signal?: AbortSignal): Promise<BlocklistEntryView[]> {
    return get<BlocklistEntryView[]>("/api/blocklist", signal);
  },
  /** Clear one blocklist entry so a later search can re-acquire the release; 404 if absent. */
  deleteBlocklist(releaseId: string): Promise<void> {
    return del<void>(`/api/blocklist/${encodeURIComponent(releaseId)}`);
  },

  listIndexers(signal?: AbortSignal): Promise<IndexerView[]> {
    return get<IndexerView[]>("/api/indexers", signal);
  },
  createIndexer(body: CreateIndexerRequest): Promise<IndexerView> {
    return post<IndexerView>("/api/indexers", body);
  },
  updateIndexer(id: number, body: UpdateIndexerRequest): Promise<IndexerView> {
    return patch<IndexerView>(`/api/indexers/${id}`, body);
  },
  deleteIndexer(id: number): Promise<void> {
    return del<void>(`/api/indexers/${id}`);
  },
  testIndexer(id: number): Promise<ProbeResult> {
    return post<ProbeResult>(`/api/indexers/${id}/test`);
  },
  probeIndexer(body: ProbeIndexerRequest): Promise<ProbeResult> {
    return post<ProbeResult>("/api/indexers/test", body);
  },

  listDownloadClients(signal?: AbortSignal): Promise<DownloadClientView[]> {
    return get<DownloadClientView[]>("/api/download-clients", signal);
  },
  createDownloadClient(body: CreateDownloadClientRequest): Promise<DownloadClientView> {
    return post<DownloadClientView>("/api/download-clients", body);
  },
  updateDownloadClient(id: number, body: UpdateDownloadClientRequest): Promise<DownloadClientView> {
    return patch<DownloadClientView>(`/api/download-clients/${id}`, body);
  },
  deleteDownloadClient(id: number): Promise<void> {
    return del<void>(`/api/download-clients/${id}`);
  },
  testDownloadClient(id: number): Promise<ProbeResult> {
    return post<ProbeResult>(`/api/download-clients/${id}/test`);
  },
  probeDownloadClient(body: ProbeDownloadClientRequest): Promise<ProbeResult> {
    return post<ProbeResult>("/api/download-clients/test", body);
  },

  listWebhooks(signal?: AbortSignal): Promise<SubscriberView[]> {
    return get<SubscriberView[]>("/api/webhooks", signal);
  },

  /** The library's own titles named by `query`, best match first, a few of each kind. */
  searchLibrary(query: string, signal?: AbortSignal): Promise<LibraryHitView[]> {
    return get<LibraryHitView[]>("/api/library/search", signal, { q: query });
  },

  plexLink(kind: TitleKind, id: number, signal?: AbortSignal): Promise<PlexLinkView> {
    return get<PlexLinkView>(`/api/${TITLE_SEGMENTS[kind]}/${id}/plex-link`, signal);
  },

  listMovies(filters: MovieListFilters = {}, signal?: AbortSignal): Promise<MovieView[]> {
    return get<MovieView[]>("/api/movies", signal, { ...filters });
  },
  addMovie(body: AddMovieRequest): Promise<MovieView> {
    return post<MovieView>("/api/movies", body);
  },
  getMovie(id: number, signal?: AbortSignal): Promise<MovieView> {
    return get<MovieView>(`/api/movies/${id}`, signal);
  },
  updateMovie(id: number, body: UpdateMovieRequest): Promise<MovieView> {
    return patch<MovieView>(`/api/movies/${id}`, body);
  },
  deleteMovie(id: number, deleteFiles: boolean): Promise<void> {
    return del<void>(`/api/movies/${id}`, { delete_files: deleteFiles });
  },
  movieHistory(id: number, signal?: AbortSignal): Promise<MovieHistoryView[]> {
    return get<MovieHistoryView[]>(`/api/movies/${id}/history`, signal);
  },
  movieAcquisition(id: number, signal?: AbortSignal): Promise<AcquisitionStatusView> {
    return get<AcquisitionStatusView>(`/api/movies/${id}/acquisition`, signal);
  },
  searchMovie(id: number): Promise<ReleaseSearchView> {
    return post<ReleaseSearchView>(`/api/movies/${id}/search`);
  },
  grabMovie(id: number, body: GrabReleaseRequest): Promise<MovieGrabAck> {
    return post<MovieGrabAck>(`/api/movies/${id}/grab`, body);
  },
  searchMissingMovie(id: number): Promise<SearchMissingView> {
    return post<SearchMissingView>(`/api/movies/${id}/search-missing`);
  },
  refreshMovie(id: number): Promise<MovieView> {
    return post<MovieView>(`/api/movies/${id}/refresh`);
  },
  listMovieFiles(id: number, signal?: AbortSignal): Promise<MovieFileView[]> {
    return get<MovieFileView[]>(`/api/movies/${id}/files`, signal);
  },
  deleteMovieFile(
    id: number,
    file: ListedFile,
    purpose: FileDeletePurpose,
  ): Promise<DeleteFileOutcome> {
    return del<DeleteFileOutcome>(
      `/api/movies/${id}/files/${file.id}`,
      fileDeleteQuery(file, purpose),
    );
  },
  lookupMovies(query: string, year?: number, signal?: AbortSignal): Promise<MovieCandidateView[]> {
    return get<MovieCandidateView[]>("/api/movies/lookup", signal, { query, year });
  },

  listSeries(filters: SeriesListFilters = {}, signal?: AbortSignal): Promise<SeriesView[]> {
    return get<SeriesView[]>("/api/series", signal, { ...filters });
  },
  addSeries(body: AddSeriesRequest): Promise<SeriesView> {
    return post<SeriesView>("/api/series", body);
  },
  getSeries(id: number, signal?: AbortSignal): Promise<SeriesDetailView> {
    return get<SeriesDetailView>(`/api/series/${id}`, signal);
  },
  deleteSeries(id: number, deleteFiles: boolean): Promise<void> {
    return del<void>(`/api/series/${id}`, { delete_files: deleteFiles });
  },
  setSeriesAliases(id: number, body: SetSeriesAliasesRequest): Promise<SeriesView> {
    return put<SeriesView>(`/api/series/${id}/aliases`, body);
  },
  listEpisodes(id: number, signal?: AbortSignal): Promise<EpisodeView[]> {
    return get<EpisodeView[]>(`/api/series/${id}/episodes`, signal);
  },
  setNewSeasonsMonitored(id: number, monitored: boolean): Promise<SeriesView> {
    return patch<SeriesView>(`/api/series/${id}`, { new_seasons: monitored });
  },
  setSeasonMonitored(id: number, number: number, monitored: boolean): Promise<SeasonView> {
    return patch<SeasonView>(`/api/series/${id}/seasons/${number}`, { monitored });
  },
  setEpisodeMonitored(id: number, episodeId: number, monitored: boolean): Promise<EpisodeView> {
    return patch<EpisodeView>(`/api/series/${id}/episodes/${episodeId}`, { monitored });
  },
  searchSeries(id: number): Promise<ReleaseSearchView> {
    return post<ReleaseSearchView>(`/api/series/${id}/search`);
  },
  searchMissingSeries(id: number): Promise<SearchMissingView> {
    return post<SearchMissingView>(`/api/series/${id}/search-missing`);
  },
  refreshSeries(id: number): Promise<SeriesRefreshView> {
    return post<SeriesRefreshView>(`/api/series/${id}/refresh`);
  },
  searchSeason(id: number, number: number): Promise<ReleaseSearchView> {
    return post<ReleaseSearchView>(`/api/series/${id}/seasons/${number}/search`);
  },
  searchEpisode(id: number, episodeId: number): Promise<ReleaseSearchView> {
    return post<ReleaseSearchView>(`/api/series/${id}/episodes/${episodeId}/search`);
  },
  grabSeries(id: number, body: GrabSeriesRequest): Promise<SeriesGrabAck> {
    return post<SeriesGrabAck>(`/api/series/${id}/grab`, body);
  },
  grabSeason(id: number, number: number, body: GrabSeriesRequest): Promise<SeriesGrabAck> {
    return post<SeriesGrabAck>(`/api/series/${id}/seasons/${number}/grab`, body);
  },
  grabEpisode(id: number, episodeId: number, body: GrabSeriesRequest): Promise<SeriesGrabAck> {
    return post<SeriesGrabAck>(`/api/series/${id}/episodes/${episodeId}/grab`, body);
  },
  seriesOwnedFiles(id: number, signal?: AbortSignal): Promise<SeriesOwnedFilesView> {
    return get<SeriesOwnedFilesView>(`/api/series/${id}/owned-files`, signal);
  },
  seriesHistory(id: number, signal?: AbortSignal): Promise<EpisodeHistoryView[]> {
    return get<EpisodeHistoryView[]>(`/api/series/${id}/history`, signal);
  },
  listEpisodeFiles(
    id: number,
    episodeId: number,
    signal?: AbortSignal,
  ): Promise<EpisodeFileView[]> {
    return get<EpisodeFileView[]>(`/api/series/${id}/episodes/${episodeId}/files`, signal);
  },
  deleteEpisodeFile(
    id: number,
    episodeId: number,
    file: ListedFile,
    purpose: FileDeletePurpose,
  ): Promise<DeleteFileOutcome> {
    return del<DeleteFileOutcome>(
      `/api/series/${id}/episodes/${episodeId}/files/${file.id}`,
      fileDeleteQuery(file, purpose),
    );
  },
  lookupSeries(query: string, year?: number, signal?: AbortSignal): Promise<SeriesCandidateView[]> {
    return get<SeriesCandidateView[]>("/api/series/lookup", signal, { query, year });
  },

  listArtists(filters: ArtistListFilters = {}, signal?: AbortSignal): Promise<ArtistView[]> {
    return get<ArtistView[]>("/api/artists", signal, { ...filters });
  },
  addArtist(body: AddArtistRequest): Promise<ArtistView> {
    return post<ArtistView>("/api/artists", body);
  },
  addArtistAlbum(id: number, body: AddArtistAlbumRequest): Promise<AlbumView> {
    return post<AlbumView>(`/api/artists/${id}/albums`, body);
  },
  getStudioAlbums(artistId: number, body: GetStudioAlbumsRequest): Promise<StudioAlbumsView> {
    return post<StudioAlbumsView>(`/api/artists/${artistId}/studio-albums`, body);
  },
  getArtist(id: number, signal?: AbortSignal): Promise<ArtistDetailView> {
    return get<ArtistDetailView>(`/api/artists/${id}`, signal);
  },
  updateArtist(id: number, body: UpdateArtistRequest): Promise<ArtistView> {
    return patch<ArtistView>(`/api/artists/${id}`, body);
  },
  deleteArtist(id: number, deleteFiles: boolean): Promise<void> {
    return del<void>(`/api/artists/${id}`, { delete_files: deleteFiles });
  },
  searchMissingArtist(id: number): Promise<SearchMissingView> {
    return post<SearchMissingView>(`/api/artists/${id}/search-missing`);
  },
  searchAlbum(id: number, albumId: number): Promise<ReleaseSearchView> {
    return post<ReleaseSearchView>(`/api/artists/${id}/albums/${albumId}/search`);
  },
  grabAlbum(id: number, albumId: number, body: GrabAlbumRequest): Promise<GrabAck> {
    return post<GrabAck>(`/api/artists/${id}/albums/${albumId}/grab`, body);
  },
  setAlbumMonitored(id: number, albumId: number, monitored: boolean): Promise<AlbumView> {
    return patch<AlbumView>(`/api/artists/${id}/albums/${albumId}`, {
      monitored,
    } satisfies SetAlbumMonitoredRequest);
  },
  setTrackMonitored(
    id: number,
    albumId: number,
    trackId: number,
    monitored: boolean,
  ): Promise<void> {
    return patch<void>(`/api/artists/${id}/albums/${albumId}/tracks/${trackId}`, {
      monitored,
    } satisfies SetTrackMonitoredRequest);
  },
  searchMissingAlbum(id: number): Promise<SearchMissingView> {
    return post<SearchMissingView>(`/api/albums/${id}/search-missing`);
  },
  /** Start the server's search of every missing album; its progress arrives on `/ws`. */
  searchAllMissingAlbums(): Promise<MissingSearchProgress> {
    return post<MissingSearchProgress>("/api/albums/search-missing");
  },
  getAlbum(id: number, signal?: AbortSignal): Promise<AlbumDetailView> {
    return get<AlbumDetailView>(`/api/albums/${id}`, signal);
  },
  deleteAlbum(id: number, deleteFiles: boolean): Promise<void> {
    return del<void>(`/api/albums/${id}`, { delete_files: deleteFiles });
  },
  refreshAlbum(id: number): Promise<AlbumRescanView> {
    return post<AlbumRescanView>(`/api/albums/${id}/refresh`);
  },
  albumAcquisition(albumId: number, signal?: AbortSignal): Promise<AcquisitionStatusView> {
    return get<AcquisitionStatusView>(`/api/albums/${albumId}/acquisition`, signal);
  },
  manualImportDownloads(
    albumId: number,
    signal?: AbortSignal,
  ): Promise<ManualImportDownloadView[]> {
    return get<ManualImportDownloadView[]>(`/api/albums/${albumId}/manual-import`, signal);
  },
  manualImportFiles(
    albumId: number,
    grabId: number,
    signal?: AbortSignal,
  ): Promise<ManualImportFileView[]> {
    return get<ManualImportFileView[]>(`/api/albums/${albumId}/manual-import/${grabId}`, signal);
  },
  manualImport(
    albumId: number,
    grabId: number,
    body: ManualImportRequest,
  ): Promise<ManualImportResultView[]> {
    return post<ManualImportResultView[]>(`/api/albums/${albumId}/manual-import/${grabId}`, body);
  },
  listAlbumFiles(albumId: number, signal?: AbortSignal): Promise<TrackFileView[]> {
    return get<TrackFileView[]>(`/api/albums/${albumId}/files`, signal);
  },
  deleteAlbumFile(
    albumId: number,
    file: ListedFile,
    purpose: FileDeletePurpose,
  ): Promise<DeleteFileOutcome> {
    return del<DeleteFileOutcome>(
      `/api/albums/${albumId}/files/${file.id}`,
      fileDeleteQuery(file, purpose),
    );
  },
  lookupArtists(query: string, signal?: AbortSignal): Promise<ArtistCandidateView[]> {
    return get<ArtistCandidateView[]>("/api/artists/lookup", signal, { query });
  },
  lookupAlbums(query: string, signal?: AbortSignal): Promise<AlbumCandidateView[]> {
    return get<AlbumCandidateView[]>("/api/albums/lookup", signal, { query });
  },

  listMetadataProfiles(signal?: AbortSignal): Promise<MetadataProfileView[]> {
    return get<MetadataProfileView[]>("/api/metadata-profiles", signal);
  },
  createMetadataProfile(body: MetadataProfileRequest): Promise<MetadataProfileView> {
    return post<MetadataProfileView>("/api/metadata-profiles", body);
  },
  updateMetadataProfile(id: number, body: MetadataProfileRequest): Promise<MetadataProfileView> {
    return patch<MetadataProfileView>(`/api/metadata-profiles/${id}`, body);
  },
  deleteMetadataProfile(id: number): Promise<void> {
    return del<void>(`/api/metadata-profiles/${id}`);
  },

  calendar(range: CalendarRange, signal?: AbortSignal): Promise<CalendarItemView[]> {
    return get<CalendarItemView[]>("/api/calendar", signal, { ...range });
  },
  listCalendarTokens(signal?: AbortSignal): Promise<CalendarTokenView[]> {
    return get<CalendarTokenView[]>("/api/calendar/tokens", signal);
  },
  createCalendarToken(body: CreateCalendarTokenRequest): Promise<CreatedCalendarToken> {
    return post<CreatedCalendarToken>("/api/calendar/tokens", body);
  },
  revokeCalendarToken(id: number): Promise<void> {
    return del<void>(`/api/calendar/tokens/${id}`);
  },

  listRootFolders(signal?: AbortSignal): Promise<RootFolderView[]> {
    return get<RootFolderView[]>("/api/root-folders", signal);
  },
  createRootFolder(body: CreateRootFolderRequest): Promise<RootFolderView> {
    return post<RootFolderView>("/api/root-folders", body);
  },
  deleteRootFolder(id: number): Promise<void> {
    return del<void>(`/api/root-folders/${id}`);
  },
  acceptRootFolderCopies(id: number): Promise<RootFolderView> {
    return post<RootFolderView>(`/api/root-folders/${id}/accept-copies`);
  },

  getCleanupSettings(signal?: AbortSignal): Promise<CleanupSettingsView> {
    return get<CleanupSettingsView>("/api/cleanup", signal);
  },
  updateCleanupSettings(body: UpdateCleanupSettingsRequest): Promise<CleanupSettingsView> {
    return put<CleanupSettingsView>("/api/cleanup", body);
  },
  listCleanupRuns(signal?: AbortSignal): Promise<CleanupRunView[]> {
    return get<CleanupRunView[]>("/api/cleanup/runs", signal);
  },
  getManualCleanupRun(signal?: AbortSignal): Promise<ManualCleanupRun> {
    return get<ManualCleanupRun>("/api/cleanup/run", signal);
  },
  startCleanup(mode: CleanupRunMode): Promise<ManualCleanupRun> {
    return post<ManualCleanupRun>("/api/cleanup/run", undefined, { mode });
  },
  listCleanupAccounts(signal?: AbortSignal): Promise<CleanupAccount[]> {
    return get<CleanupAccount[]>("/api/cleanup/accounts", signal);
  },

  getDownloadSettings(signal?: AbortSignal): Promise<DownloadSettingsView> {
    return get<DownloadSettingsView>("/api/download-settings", signal);
  },
  updateDownloadSettings(body: UpdateDownloadSettingsRequest): Promise<DownloadSettingsView> {
    return put<DownloadSettingsView>("/api/download-settings", body);
  },
  /** With `dryRun`, counts what applying the cutoff would unmonitor and changes nothing. */
  applyCutoff({ dryRun }: { dryRun: boolean }): Promise<ApplyCutoffView> {
    return post<ApplyCutoffView>("/api/download-settings/apply-cutoff", undefined, {
      dry_run: dryRun,
    });
  },

  getVersion(signal?: AbortSignal): Promise<VersionResponse> {
    return get<VersionResponse>("/api/version", signal);
  },
  /** Whether cider is up, with the id of the running process. */
  getReady(signal?: AbortSignal): Promise<ReadyResponse> {
    return get<ReadyResponse>("/ready", signal);
  },

  getMetadataSettings(signal?: AbortSignal): Promise<MetadataSettingsView> {
    return get<MetadataSettingsView>("/api/metadata-settings", signal);
  },
  updateMetadataSettings(body: UpdateMetadataSettingsRequest): Promise<MetadataSettingsView> {
    return put<MetadataSettingsView>("/api/metadata-settings", body);
  },
  testMetadataSettings(body: UpdateMetadataSettingsRequest): Promise<ProbeResult> {
    return post<ProbeResult>("/api/metadata-settings/test", body);
  },

  getPlexSettings(signal?: AbortSignal): Promise<PlexSettingsView> {
    return get<PlexSettingsView>("/api/plex-settings", signal);
  },
  updatePlexSettings(body: UpdatePlexSettingsRequest): Promise<PlexSettingsView> {
    return put<PlexSettingsView>("/api/plex-settings", body);
  },
  testPlexSettings(body: UpdatePlexSettingsRequest): Promise<ProbeResult> {
    return post<ProbeResult>("/api/plex-settings/test", body);
  },
  plexSections(body: UpdatePlexSettingsRequest): Promise<PlexSectionView[]> {
    return post<PlexSectionView[]>("/api/plex-settings/sections", body);
  },

  getJellyfinSettings(signal?: AbortSignal): Promise<JellyfinSettingsView> {
    return get<JellyfinSettingsView>("/api/jellyfin-settings", signal);
  },
  updateJellyfinSettings(body: UpdateJellyfinSettingsRequest): Promise<JellyfinSettingsView> {
    return put<JellyfinSettingsView>("/api/jellyfin-settings", body);
  },
  testJellyfinSettings(body: UpdateJellyfinSettingsRequest): Promise<ProbeResult> {
    return post<ProbeResult>("/api/jellyfin-settings/test", body);
  },

  getSecurityStatus(signal?: AbortSignal): Promise<SecurityStatusView> {
    return get<SecurityStatusView>("/api/security-status", signal);
  },

  getSetupStatus(signal?: AbortSignal): Promise<SetupStatusView> {
    return get<SetupStatusView>("/api/setup/status", signal);
  },
  completeSetup(): Promise<SetupStatusView> {
    return put<SetupStatusView>("/api/setup/status");
  },

  /** Read the current first-run library-scan status + counters. */
  scanStatus(signal?: AbortSignal): Promise<ScanStatusView> {
    return get<ScanStatusView>("/api/library/scan", signal);
  },
  /** Start a scan; single-flight, so a re-trigger while one runs throws a 409 ApiError. */
  startScan(): Promise<ScanStatusView> {
    return post<ScanStatusView>("/api/library/scan");
  },

  getReconcileSettings(signal?: AbortSignal): Promise<ReconcileSettingsView> {
    return get<ReconcileSettingsView>("/api/reconcile-settings", signal);
  },
  updateReconcileSettings(body: UpdateReconcileSettingsRequest): Promise<ReconcileSettingsView> {
    return put<ReconcileSettingsView>("/api/reconcile-settings", body);
  },

  getWebhooksSettings(signal?: AbortSignal): Promise<WebhooksSettingsView> {
    return get<WebhooksSettingsView>("/api/webhooks-settings", signal);
  },
  updateWebhooksSettings(body: UpdateWebhooksSettingsRequest): Promise<WebhooksSettingsView> {
    return put<WebhooksSettingsView>("/api/webhooks-settings", body);
  },

  getBrowseSettings(signal?: AbortSignal): Promise<BrowseSettingsView> {
    return get<BrowseSettingsView>("/api/browse-settings", signal);
  },
  updateBrowseSettings(body: UpdateBrowseSettingsRequest): Promise<BrowseSettingsView> {
    return put<BrowseSettingsView>("/api/browse-settings", body);
  },

  listQualityProfiles(signal?: AbortSignal): Promise<QualityProfileView[]> {
    return get<QualityProfileView[]>("/api/quality-profiles", signal);
  },
  createQualityProfile(body: QualityProfileRequest): Promise<QualityProfileView> {
    return post<QualityProfileView>("/api/quality-profiles", body);
  },
  updateQualityProfile(id: number, body: QualityProfileRequest): Promise<QualityProfileView> {
    return put<QualityProfileView>(`/api/quality-profiles/${id}`, body);
  },
  deleteQualityProfile(id: number): Promise<void> {
    return del<void>(`/api/quality-profiles/${id}`);
  },

  browseDir(path: string, signal?: AbortSignal): Promise<DirEntryView[]> {
    return get<DirEntryView[]>("/api/fs/browse", signal, { path });
  },

  listRequests(status?: string, signal?: AbortSignal): Promise<AdminRequestView[]> {
    return get<AdminRequestView[]>("/api/admin/requests", signal, { status });
  },
  approveRequest(id: number): Promise<AdminRequestView> {
    return post<AdminRequestView>(`/api/admin/requests/${id}/approve`);
  },
  declineRequest(id: number, body: DeclineRequestBody): Promise<AdminRequestView> {
    return post<AdminRequestView>(`/api/admin/requests/${id}/decline`, body);
  },
  listUsers(signal?: AbortSignal): Promise<UserView[]> {
    return get<UserView[]>("/api/users", signal);
  },
  createUser(body: CreateUserRequest): Promise<UserView> {
    return post<UserView>("/api/users", body);
  },
  updateUser(id: number, body: UpdateUserRequest): Promise<UserView> {
    return patch<UserView>(`/api/users/${id}`, body);
  },
  deleteUser(id: number, revokeKeys = false): Promise<void> {
    return del<void>(`/api/users/${id}`, { revoke_keys: revokeKeys || undefined });
  },
  createUserKey(id: number, body: CreateKeyRequest): Promise<CreatedKey> {
    return post<CreatedKey>(`/api/users/${id}/keys`, body);
  },
  listUserKeys(id: number, signal?: AbortSignal): Promise<ApiKeyView[]> {
    return get<ApiKeyView[]>(`/api/users/${id}/keys`, signal);
  },
  revokeUserKey(id: number, keyId: number): Promise<void> {
    return del<void>(`/api/users/${id}/keys/${keyId}`);
  },

  /** A bounded page of the scan review queue. */
  listScanReview(
    params: { limit?: number; offset?: number } = {},
    signal?: AbortSignal,
  ): Promise<ReviewPage> {
    return get<ReviewPage>("/api/library/scan/review", signal, {
      limit: params.limit,
      offset: params.offset,
    });
  },
  /** Apply one review decision: adopt a picked candidate, or skip the unit. */
  applyScanReview(body: ReviewDecisionRequest): Promise<ReviewDecisionView> {
    return post<ReviewDecisionView>("/api/library/scan/review", body);
  },
  /** One pending review row, as the queue lists it; a decided row answers `409`. */
  getScanReviewItem(id: number, signal?: AbortSignal): Promise<ReviewItemView> {
    return get<ReviewItemView>(`/api/library/scan/review/${id}`, signal);
  },
  /** The files of one review row's folder, by name, with their tags and causes. */
  listScanReviewFiles(id: number, signal?: AbortSignal): Promise<ReviewFilesView> {
    return get<ReviewFilesView>(`/api/library/scan/review/${id}/files`, signal);
  },
  /** Search another title for one pending review row; answers the row with the new candidates. */
  searchScanReview(id: number, query: string): Promise<ReviewItemView> {
    return post<ReviewItemView>(`/api/library/scan/review/${id}/search`, {
      query,
    } satisfies Schemas["ReviewSearchRequest"]);
  },
};
