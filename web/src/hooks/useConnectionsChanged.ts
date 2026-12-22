import { useQueryClient, type QueryKey } from "@tanstack/react-query";

import { queryKeys } from "@/lib/queryKeys";

/**
 * Re-reads what an added, removed, switched or tested source or download client shows in: its
 * list under `listKey`, the setup status, and Home with the settings' dots. Never rejects: a
 * failed re-read lands in that query's error state.
 */
export function useConnectionsChanged(listKey: QueryKey): () => Promise<void> {
  const queryClient = useQueryClient();
  return async () => {
    const keys = [listKey, queryKeys.setupStatus(), queryKeys.home()];
    await Promise.all(keys.map((queryKey) => queryClient.invalidateQueries({ queryKey })));
  };
}
