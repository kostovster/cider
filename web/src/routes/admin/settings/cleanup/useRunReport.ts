import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { api, type ManualCleanupRun } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";

const RUN_POLL_MS = 3_000;

// The latest run started by hand, followed while it runs; its report is read once it ends.
function useManualRun() {
  const queryClient = useQueryClient();
  return useQuery({
    queryKey: queryKeys.manualCleanupRun(),
    queryFn: async ({ signal }) => {
      const before = queryClient.getQueryData<ManualCleanupRun>(queryKeys.manualCleanupRun());
      const run = await api.getManualCleanupRun(signal);
      if (before?.state === "running" && run.state !== "running") {
        // invalidateQueries never rejects; a failed refetch shows in that query's own error.
        void queryClient.invalidateQueries({ queryKey: queryKeys.cleanupRuns() });
        void queryClient.invalidateQueries({ queryKey: queryKeys.cleanupAccounts() });
      }
      return run;
    },
    refetchInterval: (query) => (query.state.data?.state === "running" ? RUN_POLL_MS : false),
  });
}

/** "Run report now": the latest run started by hand, whether one is going, and why a start was refused. */
export function useRunReport() {
  const queryClient = useQueryClient();
  const run = useManualRun();
  const start = useMutation({
    mutationFn: () => api.startCleanup("report"),
    onSuccess: async (started) => {
      // A read sent before the start would put its older answer over this one.
      await queryClient.cancelQueries({ queryKey: queryKeys.manualCleanupRun() });
      queryClient.setQueryData(queryKeys.manualCleanupRun(), started);
    },
    onError: () => {
      // Fire-and-forget is safe: invalidateQueries never rejects.
      void showRefusingRun();
    },
  });
  // A run started elsewhere shows in place of the refusal it caused.
  const showRefusingRun = async () => {
    const queryKey = queryKeys.manualCleanupRun();
    await queryClient.invalidateQueries({ queryKey });
    if (queryClient.getQueryData<ManualCleanupRun>(queryKey)?.state === "running") {
      start.reset();
    }
  };
  return {
    run,
    isBusy: run.data?.state === "running" || start.isPending,
    refusal: start.error,
    start: () => start.mutate(),
  };
}

export type RunReport = ReturnType<typeof useRunReport>;
