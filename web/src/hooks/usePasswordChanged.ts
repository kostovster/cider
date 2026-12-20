import { useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { useForcedNavigate } from "@/components/primitives/unsaved-changes";

/** What follows a password change, which ends every session: a toast and the way to `loginPath`. */
export function usePasswordChanged(loginPath: string): () => void {
  const queryClient = useQueryClient();
  const forcedNavigate = useForcedNavigate();
  return () => {
    toast.success("Password changed. Please sign in again.");
    // A reset, not a clear: a cleared query detaches from its still-mounted observers, so an
    // identity guard that does not re-render on the navigation would keep the stale user.
    // resetQueries never rejects; a failed refetch shows in that query's own error state.
    void queryClient.resetQueries();
    forcedNavigate(loginPath, { replace: true });
  };
}
