import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";

import { api, isConflict, type NamingView, type ScanStatusView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";

const SCAN_POLL_MS = 1500;

/** The library scan's status, read again every 1.5 s while a scan runs. */
export function useScanStatus() {
  return useQuery({
    ...queries.scanStatus(),
    refetchInterval: (query) => (query.state.data?.state === "running" ? SCAN_POLL_MS : false),
  });
}

/**
 * Whether a scan runs in `now`, or has run since the status `before`, whoever started it. One
 * already running then has.
 */
export function ranSince(
  now: ScanStatusView | undefined,
  before: ScanStatusView | undefined,
): boolean {
  return (
    now?.state === "running" ||
    before?.state === "running" ||
    (before !== undefined && now?.started_at !== before.started_at)
  );
}

/**
 * Starts a scan. A start the single-flight answers 409 is no failure: it re-reads the status,
 * so a scan started elsewhere shows its progress. A failed start is one until a scan runs or
 * has run since, whoever started it.
 */
export function useStartScan() {
  const queryClient = useQueryClient();
  const now = useScanStatus().data;
  const start = useMutation({
    mutationFn: () => api.startScan(),
    onMutate: () => queryClient.getQueryData<ScanStatusView>(queryKeys.scanStatus()),
    onSuccess: (next) => queryClient.setQueryData(queryKeys.scanStatus(), next),
    onError: (err: unknown) => {
      if (isConflict(err)) {
        // invalidateQueries never rejects; a failed refetch lands in the status query's error.
        void queryClient.invalidateQueries({ queryKey: queryKeys.scanStatus() });
      }
    },
  });
  return {
    start,
    failed: start.isError && !isConflict(start.error) && !ranSince(now, start.context),
  };
}

export type StartScan = ReturnType<typeof useStartScan>;

export function hasRun(view: ScanStatusView): boolean {
  return view.started_at != null;
}

const COUNTS = [
  { key: "total_seen", label: "Seen" },
  { key: "confident", label: "Adopted" },
  { key: "needs_review", label: "Sent to review" },
  { key: "no_match", label: "No match" },
] as const satisfies readonly { key: keyof ScanStatusView; label: string }[];

/** What a running scan does while its `naming` is not null. */
export const NAMING_WORDS = "Writing names into songs";

/** How many of the songs due are done, or null while no song is due. */
export function namingFigure({ done, total }: NamingView): string | null {
  return total > 0 ? `${formatCount(done)} of ${formatCount(total)}` : null;
}

/** A scan's counts in the order the screens show them, only the ones above zero. */
export function scanCounts(view: ScanStatusView): { label: string; count: number }[] {
  return COUNTS.map(({ key, label }) => ({ label, count: view[key] })).filter(
    ({ count }) => count > 0,
  );
}
