/**
 * Auth session/CSRF helpers.
 *
 * Owns the browser side of the unified session contract: read the readable
 * `cider_csrf` cookie and produce the
 * `X-CSRF-Token` header for state-changing requests. Both the admin data layer
 * (`lib/api.ts`) and the portal (`lib/requestApi.ts`) route their mutations
 * through this one helper so the cookie name lives in a single place.
 */

/** The session-bound CSRF cookie the SPA reads and echoes back. */
export const CSRF_COOKIE = "cider_csrf";
/** The header the server compares against the session's stored token. */
export const CSRF_HEADER = "X-CSRF-Token";

const MUTATING = new Set(["POST", "PUT", "PATCH", "DELETE"]);

/** Read the current `cider_csrf` cookie value, or `null` when absent. */
export function readCsrfToken(): string | null {
  for (const pair of document.cookie.split(";")) {
    const [key, ...rest] = pair.trim().split("=");
    if (key === CSRF_COOKIE) {
      return rest.join("=");
    }
  }
  return null;
}

/**
 * The CSRF header map for a request of `method`: `{ "X-CSRF-Token": <token> }`
 * for state-changing verbs when a token is present, otherwise empty. The token
 * is read per-call so a session refresh that rotates the cookie is picked up
 * without re-instantiating the client.
 */
export function csrfHeaders(method: string): Record<string, string> {
  if (!MUTATING.has(method.toUpperCase())) {
    return {};
  }
  const token = readCsrfToken();
  return token === null ? {} : { [CSRF_HEADER]: token };
}
