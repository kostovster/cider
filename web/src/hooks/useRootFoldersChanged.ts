import { useQueryClient } from "@tanstack/react-query";

import { queryKeys } from "@/lib/queryKeys";

/**
 * Re-reads what an added, removed or changed root folder shows in: the folders, the setup status,
 * Home with the settings' dots, and the last scan's result. Never rejects: a failed re-read lands in that
 * query's error state.
 */
export function useRootFoldersChanged(): () => Promise<void> {
  const queryClient = useQueryClient();
  return async () => {
    const keys = [
      queryKeys.rootFolders(),
      queryKeys.setupStatus(),
      queryKeys.home(),
      queryKeys.scanStatus(),
    ];
    await Promise.all(keys.map((queryKey) => queryClient.invalidateQueries({ queryKey })));
  };
}
