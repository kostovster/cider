import type { ReactNode } from "react";
import { Outlet, useLocation } from "react-router";

import { useRequestIdentity } from "@/hooks/useRequestPortal";
import { PORTAL_ROOT } from "@/lib/pages";
import { ForcedNavigate } from "@/components/primitives/unsaved-changes";
import { IdentitySkeleton } from "@/routes/request/portal-skeleton";

/**
 * Gates the request portal's authenticated routes. While identity is loading it
 * shows a skeleton; an unauthenticated guest (a 401 from `/api/request/me`) is
 * redirected to the login route, carrying the location they asked for so the
 * login can restore it; an authenticated user sees the route content.
 * Renders `children` when given, otherwise an `<Outlet/>` for nested routes.
 */
export function RequireRequestUser({ children }: { children?: ReactNode }): ReactNode {
  const { isLoading, isAuthenticated } = useRequestIdentity();
  const location = useLocation();

  if (isLoading) {
    return <IdentitySkeleton />;
  }

  if (!isAuthenticated) {
    return (
      <ForcedNavigate
        to={PORTAL_ROOT}
        replace
        state={{ from: `${location.pathname}${location.search}` }}
      />
    );
  }

  return children ?? <Outlet />;
}
