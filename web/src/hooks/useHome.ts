import { useQuery, type UseQueryResult } from "@tanstack/react-query";

import { api, type HomeView } from "@/lib/api";
import { settingsHealth } from "@/lib/attention";
import { queryKeys } from "@/lib/queryKeys";

// Home's conditions change without a frame announcing them (a source starts
// failing, a grab stalls), so the Settings item's dot re-reads them like the
// pending-request count.
const HOME_POLL_MS = 60_000;

export function useHome(): UseQueryResult<HomeView> {
  return useQuery({
    queryKey: queryKeys.home(),
    queryFn: ({ signal }) => api.getHome(signal),
    refetchInterval: HOME_POLL_MS,
  });
}

/** The Settings item's health dot's words; `null` until the first read answers, or when nothing fails. */
export function useSettingsHealth(): string | null {
  const home = useHome();
  return home.data ? settingsHealth(home.data) : null;
}
