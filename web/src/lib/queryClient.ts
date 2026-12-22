import { QueryCache, QueryClient } from "@tanstack/react-query";

import { ApiError, isLibraryOff } from "@/lib/api";
import { isPortalOff, RequestApiError, RequestAuthError } from "@/lib/requestApi";
import { requestKeys } from "@/lib/requestQueryKeys";

// A failed query is retried once. A 404, a 409 or a library that is off never is: the resource
// does not exist, or is in a settled state, so a retry only repeats the answer and holds the page
// on its skeleton longer.
const QUERY_RETRIES = 1;
const NOT_FOUND = 404;
const CONFLICT = 409;
const SETTLED_STATUSES: ReadonlySet<number> = new Set([NOT_FOUND, CONFLICT]);

// An admin view re-reads data older than this when the window regains focus, so
// a phone tab brought back shows what changed while it was away.
const ADMIN_STALE_MS = 30_000;
// The request portal keeps its longer freshness and no focus re-read: its
// browse pages read the metadata provider through cider.
const PORTAL_STALE_MS = 5 * 60 * 1000;
// A page gone back to stands where it was left only while its data is still held.
const UNREAD_KEPT_MS = 30 * 60 * 1000;

// The admin client and the request portal each throw their own error type.
function isSettled(error: unknown): boolean {
  return (
    isLibraryOff(error) ||
    isPortalOff(error) ||
    ((error instanceof ApiError || error instanceof RequestApiError) &&
      SETTLED_STATUSES.has(error.status))
  );
}

function isMeKey(queryKey: readonly unknown[]): boolean {
  const me = requestKeys.me();
  return queryKey.length === me.length && me.every((part, i) => part === queryKey[i]);
}

/**
 * Builds the app-wide query client. The request portal has no live socket, so a
 * session that expires while a guest is on a `/request/*` page is only
 * observable when a data call comes back 401. Every request query that fails
 * with {@link RequestAuthError} therefore re-validates the cached `me` identity
 * — the one query `RequireRequestUser` gates on — so the guard sees the lost
 * session and redirects to the login screen without a full page reload. A 401 on
 * `me` itself is skipped: the guard already reads that query's error directly,
 * and re-invalidating it would loop.
 */
export function createAppQueryClient(): QueryClient {
  let queryClient: QueryClient;
  const queryCache = new QueryCache({
    onError: (error, query) => {
      if (error instanceof RequestAuthError && !isMeKey(query.queryKey)) {
        void queryClient.invalidateQueries({ queryKey: requestKeys.me(), exact: true });
      }
    },
  });
  queryClient = new QueryClient({
    queryCache,
    defaultOptions: {
      queries: {
        staleTime: ADMIN_STALE_MS,
        gcTime: UNREAD_KEPT_MS,
        retry: (failureCount, error) => !isSettled(error) && failureCount < QUERY_RETRIES,
        refetchOnWindowFocus: true,
      },
    },
  });
  queryClient.setQueryDefaults(requestKeys.all(), {
    staleTime: PORTAL_STALE_MS,
    refetchOnWindowFocus: false,
  });
  return queryClient;
}
