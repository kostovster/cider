/**
 * Admin route guard.
 *
 * Resolves `GET /api/me` (require_either) and gates the admin surface on the
 * returned role:
 *   - loading            → shell skeleton
 *   - 401 (no/expired)   → render the admin LoginScreen INLINE (never redirect
 *                          to the portal — that would loop)
 *   - role === "user"    → redirect to `/request`
 *   - role === "admin"   → render children
 *   - non-401 failure    → retryable error state (NOT the login screen; only a
 *                          401 routes to login)
 *
 * On a login/bootstrap success it invalidates both `me` and `bootstrapStatus`:
 * the identity refetch decides whether the admin surface mounts, and
 * dropping the cached first-run status means a login screen that stays mounted
 * (identity still 401) reflects true server state instead of first-visit copy.
 * It also registers the global session-expiry handler so a 401 on any later data
 * call refetches identity and drops back to the login screen in one place.
 */
import { useEffect, type ReactNode } from "react";
import { useQueryClient } from "@tanstack/react-query";

import { ApiError, setUnauthorizedHandler } from "@/lib/api";
import { PORTAL_ROOT } from "@/lib/pages";
import { queryKeys } from "@/lib/queryKeys";
import { ErrorState } from "@/components/primitives/error-state";
import { useMe } from "@/hooks/useMe";
import { ForcedNavigate } from "@/components/primitives/unsaved-changes";
import { ShellSkeleton } from "@/routes/admin/shell/shell-skeleton";
import { LoginScreen } from "@/routes/admin/shell/login-screen";

const UNAUTHORIZED = 401;

export function RequireAdmin({ children }: { children?: ReactNode }): ReactNode {
  const queryClient = useQueryClient();
  const me = useMe();

  const onAuthenticated = () => {
    void queryClient.invalidateQueries({ queryKey: queryKeys.me() });
    void queryClient.invalidateQueries({ queryKey: queryKeys.bootstrapStatus() });
  };

  useEffect(() => {
    // A 401 on any data call means the session expired mid-use: refetch identity
    // so this guard re-renders the login screen. The handler closes over the
    // stable queryClient only, so the effect's sole dependency is queryClient.
    setUnauthorizedHandler(() => {
      void queryClient.invalidateQueries({ queryKey: queryKeys.me() });
    });
    return () => setUnauthorizedHandler(null);
  }, [queryClient]);

  if (me.isPending) {
    return <ShellSkeleton />;
  }

  if (me.isError) {
    if (me.error instanceof ApiError && me.error.status === UNAUTHORIZED) {
      return <LoginScreen onAuthenticated={onAuthenticated} identityVerifying={me.isFetching} />;
    }
    return (
      <div className="flex min-h-screen items-center justify-center px-4">
        <ErrorState
          className="max-w-md"
          title="Couldn't verify your session"
          message="Check that the cider server is running and try again."
          onRetry={() => void me.refetch()}
        />
      </div>
    );
  }

  if (me.data.user.role !== "admin") {
    return <ForcedNavigate to={PORTAL_ROOT} replace />;
  }

  return children;
}
