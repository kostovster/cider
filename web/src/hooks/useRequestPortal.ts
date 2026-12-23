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
import { requestPlace } from "@/lib/requestPlace";
import { requestKeys } from "@/lib/requestQueryKeys";

// No `/ws` frame tells a page that a request or a download moved, so what can
// still move is asked again by polling: a request list while a request is on the way or
// downloads, a title page while its title downloads or is requested, a browse list only while
// a title on it downloads.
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
    refetchInterval: pollWhile(
      (movie: MovieBrowseDetailView) => isDownloading(movie) || movie.state === "requested",
    ),
  });
}

export function useSeriesDetail(tvdbId: number): UseQueryResult<SeriesBrowseDetailView, unknown> {
  return useQuery({
    queryKey: requestKeys.seriesDetail(tvdbId),
    queryFn: ({ signal }) => requestApi.seriesDetail(tvdbId, signal),
    retry: retryUnlessAuth,
    // Its page shows a download under what is ready too, whatever the state.
    refetchInterval: pollWhile(
      (series: SeriesBrowseDetailView) =>
        series.download_progress != null || series.season_states.some((season) => season.requested),
    ),
  });
}

const isOnTheWay = (request: RequestView): boolean => requestPlace(request) === "on_the_way";

// A finished series request goes on downloading its next episodes, so its row can move too.
const canStillMove = (request: RequestView): boolean =>
  isOnTheWay(request) ||
  (request.progress?.kind === "episodes" && request.progress.download_progress !== null);

export function useMyRequests(): UseQueryResult<RequestView[], unknown> {
  return useQuery({
    queryKey: requestKeys.myRequests(),
    queryFn: ({ signal }) => requestApi.myRequests(signal),
    retry: retryUnlessAuth,
    refetchInterval: pollWhile((requests: RequestView[]) => requests.some(canStillMove)),
  });
}

/** The caller's requests still on their way, as My requests counts them; `undefined` until they load. */
export function useOnTheWayCount(): number | undefined {
  return useMyRequests().data?.filter(isOnTheWay).length;
}

// A refused write means that what is shown is out of date, so every one ends in a
// re-read, and is pending until what is on the page shows its outcome.
function usePortalRefresh(): () => Promise<unknown> {
  const queryClient = useQueryClient();
  return () =>
    Promise.all([
      queryClient.invalidateQueries({ queryKey: requestKeys.browse() }),
      queryClient.invalidateQueries({ queryKey: requestKeys.myRequests() }),
    ]);
}

export function useCreateMovieRequest(): UseMutationResult<
  RequestView,
  unknown,
  CreateMovieRequest
> {
  return useMutation({
    mutationFn: (body: CreateMovieRequest) => requestApi.createMovieRequest(body),
    onSettled: usePortalRefresh(),
  });
}

export function useCreateSeriesRequest(): UseMutationResult<
  RequestView,
  unknown,
  CreateSeriesRequest
> {
  return useMutation({
    mutationFn: (body: CreateSeriesRequest) => requestApi.createSeriesRequest(body),
    onSettled: usePortalRefresh(),
  });
}

function sameAsk({ kind, tmdb_id, tvdb_id, season_partial }: RequestView): Promise<RequestView> {
  if (kind === "series" && tvdb_id != null) {
    return requestApi.createSeriesRequest({ tvdb_id, season_partial });
  }
  if (kind === "movie" && tmdb_id != null) {
    return requestApi.createMovieRequest({ tmdb_id });
  }
  throw new Error(`a ${kind} request without its title's id`);
}

/** Makes a request's ask again, as a request of its own. */
export function useAskAgain(): UseMutationResult<RequestView, unknown, RequestView> {
  return useMutation({
    mutationFn: (request: RequestView) => sameAsk(request),
    onSettled: usePortalRefresh(),
  });
}

export function useCancelRequest(): UseMutationResult<void, unknown, number> {
  return useMutation({
    mutationFn: (id: number) => requestApi.cancelRequest(id),
    onSettled: usePortalRefresh(),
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
