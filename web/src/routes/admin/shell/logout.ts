import { useMutation, useQueryClient } from "@tanstack/react-query";

import { useForcedNavigate } from "@/components/primitives/unsaved-changes";
import { api } from "@/lib/api";
import { ADMIN_HOME } from "@/lib/pages";
import { queryKeys } from "@/lib/queryKeys";

interface Logout {
  logOut: () => void;
  pending: boolean;
}

/** What follows the end of this session: the admin login, past any unsaved-changes prompt. */
export function useLoggedOut(): () => void {
  const queryClient = useQueryClient();
  const forcedNavigate = useForcedNavigate();
  return () => {
    forcedNavigate(ADMIN_HOME, { replace: true });
    void queryClient.invalidateQueries({ queryKey: queryKeys.me() });
  };
}

/** Ends the operator's session and opens the admin login, past any unsaved-changes prompt. */
export function useLogout(): Logout {
  const loggedOut = useLoggedOut();
  const logout = useMutation({
    mutationFn: () => api.logout(),
    onSettled: loggedOut,
  });
  return { logOut: () => logout.mutate(), pending: logout.isPending };
}
