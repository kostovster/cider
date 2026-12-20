/**
 * Where the portal login sends a visitor after a successful sign-in.
 *
 * `RequireRequestUser` stashes the location it turned away in the redirect's
 * router state, so a shared deep link to a title survives the login it triggers.
 * The value is attacker-influenceable (it comes from the URL the visitor
 * arrived on), so it is honoured only when it names a path inside the portal —
 * never an absolute URL, a protocol-relative one, or a route in the operator
 * surface.
 */

/** The portal's landing route when no specific destination was requested. */
export const PORTAL_HOME = "/request/browse";

// The portal's own login route; restoring it would bounce the user back.
const PORTAL_LOGIN = "/request";

/**
 * The safe destination for `from`, falling back to {@link PORTAL_HOME} whenever
 * it is absent, malformed, or points outside the request portal.
 */
export function portalRedirectTo(from: unknown): string {
  if (typeof from !== "string") {
    return PORTAL_HOME;
  }
  if (!from.startsWith(`${PORTAL_LOGIN}/`)) {
    return PORTAL_HOME;
  }
  return from;
}
