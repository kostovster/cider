import { useQuery, type UseQueryResult } from "@tanstack/react-query";

import { api, type Identity } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";

/** The signed-in identity, `GET /api/me`; a failed read is not retried. */
export function useMe(): UseQueryResult<Identity> {
  return useQuery({
    queryKey: queryKeys.me(),
    queryFn: ({ signal }) => api.getMe(signal),
    retry: false,
  });
}
