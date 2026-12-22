import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { api, ApiError, type ScanStatusView } from "@/lib/api";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";

const CONFLICT = 409;
const SCAN_POLL_MS = 1500;

/** The library scan's status, read again every 1.5 s while a scan runs. */
export function useScanStatus() {
  return useQuery({
    ...queries.scanStatus(),
    refetchInterval: (query) => (query.state.data?.state === "running" ? SCAN_POLL_MS : false),
  });
}

/**
 * Starts a scan. A start the single-flight answers 409 re-reads the status, so a scan
 * started elsewhere shows its progress; `alreadyRunning` says that happened.
 */
export function useStartScan() {
  const queryClient = useQueryClient();
  const start = useMutation({
    mutationFn: () => api.startScan(),
    onSuccess: (next) => queryClient.setQueryData(queryKeys.scanStatus(), next),
    onError: (err: unknown) => {
      if (isAlreadyRunning(err)) {
        // invalidateQueries never rejects; a failed refetch lands in the status query's error.
        void queryClient.invalidateQueries({ queryKey: queryKeys.scanStatus() });
      }
    },
  });
  const alreadyRunning = isAlreadyRunning(start.error);
  return { start, alreadyRunning, failed: start.isError && !alreadyRunning };
}

export function isAlreadyRunning(err: unknown): boolean {
  return err instanceof ApiError && err.status === CONFLICT;
}

export function hasRun(view: ScanStatusView): boolean {
  return view.started_at != null;
}

const COUNTS = [
  { key: "total_seen", label: "Seen" },
  { key: "confident", label: "Adopted" },
  { key: "needs_review", label: "Sent to review" },
  { key: "no_match", label: "No match" },
] as const satisfies readonly { key: keyof ScanStatusView; label: string }[];

/** A scan's counts in the order the screens show them, only the ones above zero. */
export function scanCounts(view: ScanStatusView): { label: string; count: number }[] {
  return COUNTS.map(({ key, label }) => ({ label, count: view[key] })).filter(
    ({ count }) => count > 0,
  );
}
