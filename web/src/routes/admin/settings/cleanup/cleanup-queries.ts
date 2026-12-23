import { useQuery, type UseQueryResult } from "@tanstack/react-query";

import { api, type CleanupRunView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";

export function useCleanupQueries() {
  const settings = useQuery({
    queryKey: queryKeys.cleanupSettings(),
    queryFn: ({ signal }) => api.getCleanupSettings(signal),
  });
  const runs = useQuery({
    queryKey: queryKeys.cleanupRuns(),
    queryFn: ({ signal }) => api.listCleanupRuns(signal),
  });
  // Live Plex accounts for the picker; a 409 (Plex not connected) is expected, and
  // the picker then offers the saved and last-run accounts.
  const accounts = useQuery({
    queryKey: queryKeys.cleanupAccounts(),
    queryFn: ({ signal }) => api.listCleanupAccounts(signal),
    retry: false,
  });
  return { settings, runs, accounts };
}

export type CleanupQueries = ReturnType<typeof useCleanupQueries>;

export type Runs = UseQueryResult<CleanupRunView[]>;

/** The newest run, none once a read of the runs failed. */
export function shownRun(runs: Runs): CleanupRunView | undefined {
  return runs.isError ? undefined : runs.data?.[0];
}
