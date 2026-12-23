import { useLocation } from "react-router";
import { useQueryClient } from "@tanstack/react-query";

import { SignInForm, SignInScreen } from "@/components/blocks/sign-in-form";
import { ForcedNavigate, useForcedNavigate } from "@/components/primitives/unsaved-changes";
import { useRequestIdentity } from "@/hooks/useRequestPortal";
import { api } from "@/lib/api";
import { requestKeys } from "@/lib/requestQueryKeys";
import { PortalSkeleton } from "@/routes/request/portal-skeleton";
import { portalRedirectTo } from "@/routes/request/redirect";

function sentFrom(state: unknown): unknown {
  return typeof state === "object" && state !== null && "from" in state ? state.from : undefined;
}

/**
 * The request portal's sign-in screen at `/request`. A signed-in visitor, or one who has just
 * signed in, goes on to the portal page that sent them here, else Browse.
 */
export function Login() {
  const forcedNavigate = useForcedNavigate();
  const location = useLocation();
  const destination = portalRedirectTo(sentFrom(location.state));
  const queryClient = useQueryClient();
  const { isLoading, isAuthenticated } = useRequestIdentity();

  if (isLoading) {
    return <PortalSkeleton />;
  }
  if (isAuthenticated) {
    return <ForcedNavigate to={destination} replace />;
  }

  return (
    <SignInScreen heading="Sign in to request movies and series">
      <SignInForm
        submit={({ username, password }) => api.login({ username, password })}
        onSignedIn={() => {
          // invalidateQueries never rejects; a failed refetch shows in that query's own error state.
          void queryClient.invalidateQueries({ queryKey: requestKeys.me() });
          forcedNavigate(destination, { replace: true });
        }}
      />
    </SignInScreen>
  );
}
