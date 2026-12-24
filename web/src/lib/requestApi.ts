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

async function toError(res: Response): Promise<RequestApiError | RequestAuthError> {
  if (res.status === UNAUTHENTICATED) {
    return new RequestAuthError();
  }
  let code = "error";
  let message = res.statusText || `request failed (${res.status})`;
  try {
    const body: unknown = await res.json();
    if (typeof body === "object" && body !== null) {
      const envelope: { code?: unknown; message?: unknown } = body;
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

async function call<M extends Method, P extends PathOf<M>, Q>(
  method: M,
  template: P,
  ...[options]: OptionsArgument<M, P, Q>
): Promise<Answer<M, P>> {
  const { path, body, query, signal }: RequestOptions = options ?? {};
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
  const res = await fetch(buildUrl(fillPath(template, path), query), init);
  if (!res.ok) {
    throw await toError(res);
  }
  // The password change answers 200 with an empty body; a blank payload is
  // `undefined`, not a `res.json()` SyntaxError after the change went through.
  const text = res.status === NO_CONTENT ? "" : await res.text();
  // eslint-disable-next-line @typescript-eslint/consistent-type-assertions -- the type is generated from the server's own spec, and the browser holds nothing to check an answer with
  return (text === "" ? undefined : JSON.parse(text)) as Answer<M, P>;
}

export const requestApi = {
  logout() {
    return call("post", "/api/request/logout");
  },

  me(signal?: AbortSignal) {
    return call("get", "/api/request/me", { signal });
  },

  browseMovies(q: string, signal?: AbortSignal) {
    return call("get", "/api/request/browse/movies", { query: { q }, signal });
  },
  browseSeries(q: string, signal?: AbortSignal) {
    return call("get", "/api/request/browse/series", { query: { q }, signal });
  },
  movieDetail(tmdbId: number, signal?: AbortSignal) {
    return call("get", "/api/request/browse/movies/{tmdb_id}", {
      path: { tmdb_id: tmdbId },
      signal,
    });
  },
  seriesDetail(tvdbId: number, signal?: AbortSignal) {
    return call("get", "/api/request/browse/series/{tvdb_id}", {
      path: { tvdb_id: tvdbId },
      signal,
    });
  },

  createMovieRequest(body: CreateMovieRequest) {
    return call("post", "/api/request/movies", { body });
  },
  createSeriesRequest(body: CreateSeriesRequest) {
    return call("post", "/api/request/series", { body });
  },

  myRequests(signal?: AbortSignal) {
    return call("get", "/api/request/me/requests", { signal });
  },
  cancelRequest(id: number) {
    return call("delete", "/api/request/me/requests/{id}", { path: { id } });
  },

  /** Revokes every session of the user; a 401 means the current password did not verify. */
  changePassword(body: ChangePasswordRequest) {
    return call("post", "/api/me/password", { body });
  },
};
