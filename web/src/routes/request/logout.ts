import { useForcedNavigate } from "@/components/primitives/unsaved-changes";
import { useLogout } from "@/hooks/useRequestPortal";

interface PortalLogout {
  logOut: () => void;
  pending: boolean;
}

/** Ends the requester's session and opens the portal sign-in, past any unsaved-changes prompt. */
export function usePortalLogout(): PortalLogout {
  const logout = useLogout();
  const forcedNavigate = useForcedNavigate();
  return {
    logOut: () =>
      logout.mutate(undefined, {
        onSettled: () => forcedNavigate("/request", { replace: true }),
      }),
    pending: logout.isPending,
  };
}
