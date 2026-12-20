import type { ReactNode } from "react";
import { Outlet, useLocation } from "react-router";

import { useRequestIdentity } from "@/hooks/useRequestPortal";
import { ForcedNavigate } from "@/components/primitives/unsaved-changes";
import { Skeleton } from "@/components/ui/skeleton";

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
    return (
      <div className="mx-auto flex max-w-md flex-col gap-3 p-6" aria-busy="true">
        <Skeleton className="h-8 w-full" />
        <Skeleton className="h-8 w-full" />
      </div>
    );
  }

  if (!isAuthenticated) {
    return (
      <ForcedNavigate
        to="/request"
        replace
        state={{ from: `${location.pathname}${location.search}` }}
      />
    );
  }

  return children ?? <Outlet />;
}
