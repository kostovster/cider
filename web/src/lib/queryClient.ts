import { hashKey, QueryCache, QueryClient } from "@tanstack/react-query";

import { ApiError, isLibraryOff, type Identity } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { isPortalOff, RequestApiError, RequestAuthError, type MeResponse } from "@/lib/requestApi";
import { requestKeys } from "@/lib/requestQueryKeys";

// A failed query is retried once. A 404, a 409 or a library that is off never is: the resource
// does not exist, or is in a settled state, so a retry only repeats the answer and holds the page
// on its skeleton longer.
const QUERY_RETRIES = 1;
const UNAUTHORIZED = 401;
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

const ADMIN_ME = hashKey(queryKeys.me());
const PORTAL_ME = hashKey(requestKeys.me());

// Whose session the answer of either app's identity read is of, `null` for any other read.
function accountIn(queryHash: string, data: unknown): number | null {
  /* eslint-disable @typescript-eslint/consistent-type-assertions -- the cache gives an answer untyped; its key says which read's it is */
  if (queryHash === ADMIN_ME) {
    return (data as Identity).user.id;
  }
  return queryHash === PORTAL_ME ? (data as MeResponse).id : null;
  /* eslint-enable @typescript-eslint/consistent-type-assertions */
}

function isSignedOut(error: Error): boolean {
  return (
    error instanceof RequestAuthError ||
    (error instanceof ApiError && error.status === UNAUTHORIZED)
  );
}

/**
 * Builds the app-wide query client. What an account read never outlives it: once its session has
 * ended, or another account has signed in, in either app, every read but the identity goes, and
 * what is on the page is read anew. The request portal has no live socket, so a request query
 * refused as signed out has the identity read again, which its guard waits on.
 */
export function createAppQueryClient(): QueryClient {
  let account: number | null = null;
  const queryCache = new QueryCache({
    onSuccess: (data, { queryHash }) => {
      const found = accountIn(queryHash, data);
      if (found === null) {
        return;
      }
      if (account !== null && account !== found) {
        // A failed re-read lands in that query's own error state.
        void queryClient.resetQueries({ predicate: (query) => query.queryHash !== queryHash });
      }
      account = found;
    },
    onError: (error, { queryHash }) => {
      if (!isSignedOut(error)) {
        return;
      }
      if (queryHash === ADMIN_ME || queryHash === PORTAL_ME) {
        if (account !== null) {
          account = null;
          queryClient.removeQueries({ predicate: (query) => query.queryHash !== queryHash });
        }
      } else if (error instanceof RequestAuthError) {
        // invalidateQueries never rejects; the guard reads the identity's own error.
        void queryClient.invalidateQueries({ queryKey: requestKeys.me(), exact: true });
      }
    },
  });
  const queryClient = new QueryClient({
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
