import { useQueryClient } from "@tanstack/react-query";

import { queryKeys } from "@/lib/queryKeys";

/**
 * Re-reads what an added, changed, removed, switched or tested source or download client shows
 * in: both lists, since an slskd is in each, the setup status, and Home with the settings' dots.
 * Never rejects: a failed re-read lands in that query's error state.
 */
export function useConnectionsChanged(): () => Promise<void> {
  const queryClient = useQueryClient();
  return async () => {
    const keys = [
      queryKeys.indexers(),
      queryKeys.downloadClients(),
      queryKeys.setupStatus(),
      queryKeys.home(),
    ];
    await Promise.all(keys.map((queryKey) => queryClient.invalidateQueries({ queryKey })));
  };
}
