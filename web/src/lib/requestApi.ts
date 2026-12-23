import type { components } from "@/types/api.gen";

import type { PlexLinkView } from "@/lib/plexLink";
import type { PortalKind } from "@/lib/portalKind";
import { csrfHeaders } from "@/lib/session";
import { TITLE_SEGMENTS } from "@/lib/titlePath";

type Schemas = components["schemas"];

export type MeResponse = Schemas["MeResponse"];
export type MovieCardView = Schemas["MovieCardView"];
export type SeriesCardView = Schemas["SeriesCardView"];
export type MovieBrowseDetailView = Schemas["MovieBrowseDetailView"];
export type SeriesBrowseDetailView = Schemas["SeriesBrowseDetailView"];
export type EpisodesReadyView = Schemas["EpisodesReadyView"];
export type RequestView = Schemas["RequestView"];
export type CreateMovieRequest = Schemas["CreateMovieRequest"];
export type CreateSeriesRequest = Schemas["CreateSeriesRequest"];
type ChangePasswordRequest = Schemas["ChangePasswordRequest"];

const UNAUTHENTICATED = 401;
const NO_CONTENT = 204;
const CONFLICT = 409;
const SERVICE_UNAVAILABLE = 503;
const UNAVAILABLE_CODE = "unavailable";

/** Thrown on a 401 so the UI can route the guest back to the login screen. */
export class RequestAuthError extends Error {
  constructor(message = "not authenticated") {
    super(message);
    this.name = "RequestAuthError";
  }
}

/** Thrown on any other non-2xx response. Carries the server's error envelope. */
export class RequestApiError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "RequestApiError";
    this.status = status;
    this.code = code;
  }
}

/** Whether `error` is the server's refusal of a write what is shown no longer allows. */
export function isConflict(error: unknown): boolean {
  return error instanceof RequestApiError && error.status === CONFLICT;
}

/** What to say of a request that was not made. */
export function requestFailure(error: unknown): string {
  return error instanceof RequestApiError ? error.message : "The request did not go through.";
}

/** What to say of a request that was not taken back. */
export function cancelFailure(error: unknown): string {
  return error instanceof RequestApiError ? error.message : "The cancel did not go through.";
}

/** Whether `error` says the owner has not set up what the portal's titles come from. */
export function isPortalOff(error: unknown): boolean {
  return (
    error instanceof RequestApiError &&
    error.status === SERVICE_UNAVAILABLE &&
    error.code === UNAVAILABLE_CODE
  );
}

function buildUrl(path: string, query?: Record<string, string | undefined>): string {
  const url = new URL(path, window.location.origin);
  if (query) {
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined && value !== "") {
        url.searchParams.set(key, value);
      }
    }
  }
  return url.toString();
}

async function toError(res: Response): Promise<RequestApiError | RequestAuthError> {
  if (res.status === UNAUTHENTICATED) {
    return new RequestAuthError();
  }
  let code = "error";
  let message = res.statusText || `request failed (${res.status})`;
  try {
    const body: unknown = await res.json();
    if (typeof body === "object" && body !== null) {
      const envelope = body as { code?: unknown; message?: unknown };
      if (typeof envelope.message === "string" && envelope.message) {
        message = envelope.message;
      }
      if (typeof envelope.code === "string" && envelope.code) {
        code = envelope.code;
      }
    }
  } catch {
    // Non-JSON error body — keep the status-derived message.
  }
  return new RequestApiError(res.status, code, message);
}

interface RequestOptions {
  method?: string;
  body?: unknown;
  query?: Record<string, string | undefined>;
  signal?: AbortSignal;
}

async function call<T>(path: string, opts: RequestOptions = {}): Promise<T> {
  const { method = "GET", body, query, signal } = opts;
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
    throw await toError(res);
  }
  if (res.status === NO_CONTENT) {
    return undefined as T;
  }
  // The password change answers 200 with an empty body; a blank payload is
  // `undefined`, not a `res.json()` SyntaxError after the change went through.
  const text = await res.text();
  return (text === "" ? undefined : JSON.parse(text)) as T;
}

export const requestApi = {
  logout(): Promise<void> {
    return call<void>("/api/request/logout", { method: "POST" });
  },

  me(signal?: AbortSignal): Promise<MeResponse> {
    return call<MeResponse>("/api/request/me", { ...(signal ? { signal } : {}) });
  },

  browseMovies(q: string, signal?: AbortSignal): Promise<MovieCardView[]> {
    return call<MovieCardView[]>("/api/request/browse/movies", {
      query: { q },
      ...(signal ? { signal } : {}),
    });
  },
  browseSeries(q: string, signal?: AbortSignal): Promise<SeriesCardView[]> {
    return call<SeriesCardView[]>("/api/request/browse/series", {
      query: { q },
      ...(signal ? { signal } : {}),
    });
  },
  movieDetail(tmdbId: number, signal?: AbortSignal): Promise<MovieBrowseDetailView> {
    return call<MovieBrowseDetailView>(`/api/request/browse/movies/${tmdbId}`, {
      ...(signal ? { signal } : {}),
    });
  },
  seriesDetail(tvdbId: number, signal?: AbortSignal): Promise<SeriesBrowseDetailView> {
    return call<SeriesBrowseDetailView>(`/api/request/browse/series/${tvdbId}`, {
      ...(signal ? { signal } : {}),
    });
  },
  /** Where the title with this TMDB (movie) or TVDB (series) id opens in Plex. */
  plexLink({
    kind,
    id,
    signal,
  }: {
    kind: PortalKind;
    id: number;
    signal: AbortSignal;
  }): Promise<PlexLinkView> {
    return call<PlexLinkView>(`/api/request/browse/${TITLE_SEGMENTS[kind]}/${id}/plex-link`, {
      signal,
    });
  },

  createMovieRequest(body: CreateMovieRequest): Promise<RequestView> {
    return call<RequestView>("/api/request/movies", { method: "POST", body });
  },
  createSeriesRequest(body: CreateSeriesRequest): Promise<RequestView> {
    return call<RequestView>("/api/request/series", { method: "POST", body });
  },

  myRequests(signal?: AbortSignal): Promise<RequestView[]> {
    return call<RequestView[]>("/api/request/me/requests", {
      ...(signal ? { signal } : {}),
    });
  },
  cancelRequest(id: number): Promise<void> {
    return call<void>(`/api/request/me/requests/${id}`, { method: "DELETE" });
  },

  /** Revokes every session of the user; a 401 means the current password did not verify. */
  changePassword(body: ChangePasswordRequest): Promise<void> {
    return call<void>("/api/me/password", { method: "POST", body });
  },
};
