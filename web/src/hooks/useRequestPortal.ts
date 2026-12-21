import {
  useMutation,
  useQuery,
  useQueryClient,
  type UseMutationResult,
  type UseQueryResult,
} from "@tanstack/react-query";

import {
  RequestAuthError,
  requestApi,
  type CreateMovieRequest,
  type CreateSeriesRequest,
  type MeResponse,
  type MovieBrowseDetailView,
  type MovieCardView,
  type RequestView,
  type SeriesBrowseDetailView,
  type SeriesCardView,
} from "@/lib/requestApi";
import { requestKeys } from "@/lib/requestQueryKeys";

// No `/ws` frame tells a page that a request or a download moved, so what can
// still move is asked again by polling: a request list while a request is open,
// a browse list or title page only while a title on it downloads.
/** How often, in milliseconds, a read that can still move is asked again. */
export const REQUESTS_POLL_MS = 5_000;

const isDownloading = (title: { state: MovieCardView["state"] }): boolean =>
  title.state === "downloading";

function pollWhile<T>(canMove: (data: T) => boolean) {
  return ({ state }: { state: { data: T | undefined } }): number | false =>
    state.data !== undefined && canMove(state.data) ? REQUESTS_POLL_MS : false;
}

// A 401 is the unauthenticated signal; never retry it.
function retryUnlessAuth(failureCount: number, error: unknown): boolean {
  if (error instanceof RequestAuthError) {
    return false;
  }
  return failureCount < 1;
}

export interface RequestIdentity {
  user: MeResponse | undefined;
  isLoading: boolean;
  isAuthenticated: boolean;
  isUnauthenticated: boolean;
}

/** Loads the signed-in request user; distinguishes unauthenticated (401) from loading. */
export function useRequestIdentity(): RequestIdentity {
  const query = useQuery({
    queryKey: requestKeys.me(),
    queryFn: ({ signal }) => requestApi.me(signal),
    retry: retryUnlessAuth,
    staleTime: 30_000,
  });
  const isUnauthenticated = query.error instanceof RequestAuthError;
  return {
    user: query.data,
    isLoading: query.isLoading,
    isAuthenticated: query.data !== undefined && !isUnauthenticated,
    isUnauthenticated,
  };
}

export function useBrowseMovies(
  q: string,
  enabled = true,
): UseQueryResult<MovieCardView[], unknown> {
  return useQuery({
    queryKey: requestKeys.browseMovies(q),
    queryFn: ({ signal }) => requestApi.browseMovies(q, signal),
    retry: retryUnlessAuth,
    refetchInterval: pollWhile((cards: MovieCardView[]) => cards.some(isDownloading)),
    enabled,
  });
}

export function useBrowseSeries(
  q: string,
  enabled = true,
): UseQueryResult<SeriesCardView[], unknown> {
  return useQuery({
    queryKey: requestKeys.browseSeries(q),
    queryFn: ({ signal }) => requestApi.browseSeries(q, signal),
    retry: retryUnlessAuth,
    refetchInterval: pollWhile((cards: SeriesCardView[]) => cards.some(isDownloading)),
    enabled,
  });
}

export function useMovieDetail(tmdbId: number): UseQueryResult<MovieBrowseDetailView, unknown> {
  return useQuery({
    queryKey: requestKeys.movieDetail(tmdbId),
    queryFn: ({ signal }) => requestApi.movieDetail(tmdbId, signal),
    retry: retryUnlessAuth,
    refetchInterval: pollWhile(isDownloading),
  });
}

export function useSeriesDetail(tvdbId: number): UseQueryResult<SeriesBrowseDetailView, unknown> {
  return useQuery({
    queryKey: requestKeys.seriesDetail(tvdbId),
    queryFn: ({ signal }) => requestApi.seriesDetail(tvdbId, signal),
    retry: retryUnlessAuth,
    refetchInterval: pollWhile(isDownloading),
  });
}

export function useMyRequests(): UseQueryResult<RequestView[], unknown> {
  return useQuery({
    queryKey: requestKeys.myRequests(),
    queryFn: ({ signal }) => requestApi.myRequests(signal),
    retry: retryUnlessAuth,
    refetchInterval: pollWhile((requests: RequestView[]) => requests.some(isOpenRequest)),
  });
}

/** Whether a request is still on its way: waiting for approval or approved. */
export function isOpenRequest(request: Pick<RequestView, "status">): boolean {
  return request.status === "pending" || request.status === "approved";
}

/** The caller's requests still on their way; `undefined` until they load. */
export function useOpenRequestCount(): number | undefined {
  return useMyRequests().data?.filter(isOpenRequest).length;
}

export function useCreateMovieRequest(): UseMutationResult<
  RequestView,
  unknown,
  CreateMovieRequest
> {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: CreateMovieRequest) => requestApi.createMovieRequest(body),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: requestKeys.myRequests() });
    },
  });
}

export function useCreateSeriesRequest(): UseMutationResult<
  RequestView,
  unknown,
  CreateSeriesRequest
> {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (body: CreateSeriesRequest) => requestApi.createSeriesRequest(body),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: requestKeys.myRequests() });
    },
  });
}

export function useCancelRequest(): UseMutationResult<void, unknown, number> {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: number) => requestApi.cancelRequest(id),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: requestKeys.myRequests() });
    },
  });
}

export function useLogout(): UseMutationResult<void, unknown, void> {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: () => requestApi.logout(),
    onSuccess: () => {
      queryClient.removeQueries({ queryKey: requestKeys.me() });
    },
  });
}
