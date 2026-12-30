import { queryOptions } from "@tanstack/react-query";

import { api } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";

const CLIENTS_POLL_MS = 60_000;
const CLIENT_CHECKING_POLL_MS = 3_000;

/**
 * The reads several screens make, each its query key with the call that fills it. A reader
 * spreads an entry and adds its own options: `useQuery({ ...queries.users(), enabled })`.
 */
export const queries = {
  qualityProfiles: () =>
    queryOptions({
      queryKey: queryKeys.qualityProfiles(),
      queryFn: ({ signal }) => api.listQualityProfiles(signal),
    }),
  metadataProfiles: () =>
    queryOptions({
      queryKey: queryKeys.metadataProfiles(),
      queryFn: ({ signal }) => api.listMetadataProfiles(signal),
    }),
  rootFolders: () =>
    queryOptions({
      queryKey: queryKeys.rootFolders(),
      queryFn: ({ signal }) => api.listRootFolders(signal),
    }),
  /** The folders in `path`; for the empty path, the folders cider sees. */
  browse: (path: string) =>
    queryOptions({
      queryKey: queryKeys.browse(path),
      queryFn: ({ signal }) => api.browseDir(path, signal),
    }),
  indexers: () =>
    queryOptions({
      queryKey: queryKeys.indexers(),
      queryFn: ({ signal }) => api.listIndexers(signal),
    }),
  downloadClients: () =>
    queryOptions({
      queryKey: queryKeys.downloadClients(),
      queryFn: ({ signal }) => api.listDownloadClients(signal),
      // A new client is read within seconds, while the operator looks at it.
      refetchInterval: ({ state }) =>
        state.data?.some((client) => client.enabled && !client.health)
          ? CLIENT_CHECKING_POLL_MS
          : CLIENTS_POLL_MS,
    }),
  blocklist: () =>
    queryOptions({
      queryKey: queryKeys.blocklist(),
      queryFn: ({ signal }) => api.listBlocklist(signal),
    }),
  users: () =>
    queryOptions({
      queryKey: queryKeys.users(),
      queryFn: ({ signal }) => api.listUsers(signal),
    }),
  setupStatus: () =>
    queryOptions({
      queryKey: queryKeys.setupStatus(),
      queryFn: ({ signal }) => api.getSetupStatus(signal),
    }),
  scanStatus: () =>
    queryOptions({
      queryKey: queryKeys.scanStatus(),
      queryFn: ({ signal }) => api.scanStatus(signal),
    }),
  librarySettings: () =>
    queryOptions({
      queryKey: queryKeys.librarySettings(),
      queryFn: ({ signal }) => api.getLibrarySettings(signal),
    }),
  subtitleSettings: () =>
    queryOptions({
      queryKey: queryKeys.subtitleSettings(),
      queryFn: ({ signal }) => api.getSubtitleSettings(signal),
    }),
  subtitles: () =>
    queryOptions({
      queryKey: queryKeys.subtitles(),
      queryFn: ({ signal }) => api.getSubtitles(signal),
    }),
  plexSettings: () =>
    queryOptions({
      queryKey: queryKeys.plexSettings(),
      queryFn: ({ signal }) => api.getPlexSettings(signal),
    }),
  jellyfinSettings: () =>
    queryOptions({
      queryKey: queryKeys.jellyfinSettings(),
      queryFn: ({ signal }) => api.getJellyfinSettings(signal),
    }),
  metadataSettings: () =>
    queryOptions({
      queryKey: queryKeys.metadataSettings(),
      queryFn: ({ signal }) => api.getMetadataSettings(signal),
    }),
  webhooksSettings: () =>
    queryOptions({
      queryKey: queryKeys.webhooksSettings(),
      queryFn: ({ signal }) => api.getWebhooksSettings(signal),
    }),
  movieLookup: (query: string) =>
    queryOptions({
      queryKey: queryKeys.movieLookup(query),
      queryFn: ({ signal }) => api.lookupMovies(query, signal),
    }),
  seriesLookup: (query: string) =>
    queryOptions({
      queryKey: queryKeys.seriesLookup(query),
      queryFn: ({ signal }) => api.lookupSeries(query, signal),
    }),
  artistLookup: (query: string) =>
    queryOptions({
      queryKey: queryKeys.artistLookup(query),
      queryFn: ({ signal }) => api.lookupArtists(query, signal),
    }),
  albumLookup: (query: string) =>
    queryOptions({
      queryKey: queryKeys.albumLookup(query),
      queryFn: ({ signal }) => api.lookupAlbums(query, signal),
    }),
};
