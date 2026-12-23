import { useQuery, type QueryKey } from "@tanstack/react-query";

import { api } from "@/lib/api";
import type { PlexLinkView, PlexListing } from "@/lib/plexLink";
import type { PortalKind } from "@/lib/portalKind";
import { queryKeys } from "@/lib/queryKeys";
import { requestApi } from "@/lib/requestApi";
import { requestKeys } from "@/lib/requestQueryKeys";
import type { TitleKind } from "@/lib/titlePath";

// How often Plex is asked again for a title whose newest file it may still be scanning for.
const PLEX_LISTS_POLL_MS = 30_000;

interface PlexSubject<K> {
  readonly kind: K;
  readonly id: number;
  readonly onDisk: boolean;
}

interface PlexRead {
  queryKey: QueryKey;
  queryFn: (context: { signal: AbortSignal }) => Promise<PlexLinkView>;
}

// Asked as the page opens and at nothing else that re-reads it: a lookup costs Plex several
// requests, and an import of any other title re-reads every open page.
function useListing(read: PlexRead, onDisk: boolean): PlexListing | null {
  const { data, isSuccess } = useQuery({
    ...read,
    enabled: onDisk,
    staleTime: 0,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    refetchInterval: ({ state }) =>
      state.status === "success" && state.data?.kind === "not_listed_yet"
        ? PLEX_LISTS_POLL_MS
        : false,
  });
  return onDisk && isSuccess && data.kind === "listed" ? data : null;
}

/**
 * Where a title of the library opens in Plex; `null` while it does not. Plex is asked only for
 * a title with something `onDisk`.
 */
export function usePlexLink({ kind, id, onDisk }: PlexSubject<TitleKind>): PlexListing | null {
  return useListing(
    {
      queryKey: queryKeys.plexLink(kind, id),
      queryFn: ({ signal }) => api.plexLink(kind, id, signal),
    },
    onDisk,
  );
}

/**
 * Where a title of the request portal opens in Plex, `id` its provider's; `null` while it does
 * not. Plex is asked only for a title with something `onDisk`.
 */
export function usePortalPlexLink({
  kind,
  id,
  onDisk,
}: PlexSubject<PortalKind>): PlexListing | null {
  return useListing(
    {
      queryKey: requestKeys.plexLink(kind, id),
      queryFn: ({ signal }) => requestApi.plexLink({ kind, id, signal }),
    },
    onDisk,
  );
}
