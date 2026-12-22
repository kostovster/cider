import { useNavigate } from "react-router";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { toast } from "sonner";

import { api, ApiError } from "@/lib/api";
import type {
  AddArtistRequest,
  AddMovieRequest,
  AddSeriesRequest,
  AlbumView,
  SeasonMonitorInput,
} from "@/lib/api";
import { searchStartPhrase } from "@/lib/movieMeta";
import { albumAddedNotice } from "@/lib/musicMeta";
import { queryKeys } from "@/lib/queryKeys";
import { titlePath } from "@/lib/titlePath";
import { unreachable } from "@/lib/utils";
import { addIds, albumOf } from "@/components/blocks/add-title/pick";
import type { AddPick, AddTitleKind } from "@/store/add-title";

export const SEASON_MONITORS = [
  { value: "LatestOnly", label: "Latest season only" },
  { value: "All", label: "All seasons" },
  { value: "None", label: "None" },
] as const satisfies ReadonlyArray<{ value: SeasonMonitorInput; label: string }>;

export function configureSchema(kind: AddTitleKind) {
  return z.object({
    rootFolderId: z.string().min(1),
    profileId: z.string().min(1),
    metadataProfileId: kind === "artist" ? z.string().min(1) : z.string(),
    seasonMonitor: z.enum(SEASON_MONITORS.map((option) => option.value)),
    monitored: z.boolean(),
  });
}

export type ConfigureValues = z.infer<ReturnType<typeof configureSchema>>;

// The server starts the added title's search itself; the toast says when it starts.
export function useAddTitle(pick: AddPick, onAdded: () => void) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { kind } = pick;
  const pickedAlbum = albumOf(pick);

  const added = (message: string, path: string) => {
    // The new title counts toward its quality profile's title count.
    void queryClient.invalidateQueries({ queryKey: queryKeys.qualityProfiles() });
    toast.success(message);
    onAdded();
    navigate(path);
  };
  const searchedNow = (title: string, monitored: boolean) =>
    monitored ? `Added “${title}”, searching now` : `Added “${title}”`;
  // The add monitors the picked album alone, and answers the artist.
  const addedAlbum = async (artistId: number, title: string) => {
    let album: AlbumView | undefined;
    try {
      const detail = await queryClient.fetchQuery({
        queryKey: queryKeys.artist(artistId),
        queryFn: ({ signal }) => api.getArtist(artistId, signal),
        staleTime: 0,
      });
      album = detail.albums.find((candidate) => candidate.monitored);
    } catch {
      // The add went through; the artist's page reads the same address and shows what failed.
    }
    if (album === undefined) {
      added(`Added “${title}”`, titlePath("artist", artistId));
    } else {
      added(albumAddedNotice(album), titlePath("album", album.id));
    }
  };

  const addMovie = useMutation({
    mutationFn: (body: AddMovieRequest) => api.addMovie(body),
    onSuccess: (movie) =>
      added(`Added “${movie.title}”, ${searchStartPhrase(movie)}`, titlePath("movie", movie.id)),
  });
  const addSeries = useMutation({
    mutationFn: (body: AddSeriesRequest) => api.addSeries(body),
    onSuccess: (series) =>
      added(searchedNow(series.title, series.monitored), titlePath("series", series.id)),
  });
  const addArtist = useMutation({
    mutationFn: (body: AddArtistRequest) => api.addArtist(body),
    // Awaited, so the dialog stays pending until the picked album's page can open.
    onSuccess: (artist) =>
      pickedAlbum === null
        ? added(searchedNow(artist.name, artist.monitored), titlePath("artist", artist.id))
        : addedAlbum(artist.id, pickedAlbum.title),
    onError: (err: unknown, body) => {
      // A 409 has two causes. The artist is already tracked (an artist pick of a
      // held artist, or an album pick while the library's artist list did not yet
      // show it): that artist opens instead of dead-ending. Or another artist's
      // album holds the picked release group: no artist matches, and the refusal
      // stays in the dialog.
      if (err instanceof ApiError && err.status === 409) {
        // Fire-and-forget is safe: a failed lookup leaves the 409 shown in the dialog.
        void api.listArtists().then((artists) => {
          const existing = artists.find((artist) => artist.mb_id === body.mb_id);
          if (existing) {
            toast.info(`“${existing.name}” is already in the library, so it opens instead.`);
            onAdded();
            navigate(titlePath("artist", existing.id));
          }
        });
      }
    },
  });

  const { seriesTmdbId, artistMbId, releaseGroupMbId } = addIds(pick);

  const add = (values: ConfigureValues) => {
    const placement = {
      root_folder_id: Number(values.rootFolderId),
      quality_profile_id: Number(values.profileId),
    };
    switch (pick.kind) {
      case "movie":
        // A movie is monitored by definition: the modal shows no monitor toggle for it.
        addMovie.mutate({
          tmdb_id: pick.candidate.tmdb_id,
          ...placement,
          monitored: true,
        });
        return;
      case "series":
        if (seriesTmdbId === null) {
          return;
        }
        addSeries.mutate({
          tmdb_id: seriesTmdbId,
          ...placement,
          season_monitor: values.seasonMonitor,
          monitored: values.monitored,
        });
        return;
      case "artist":
        if (artistMbId === null) {
          return;
        }
        addArtist.mutate({
          mb_id: artistMbId,
          ...placement,
          metadata_profile_id: Number(values.metadataProfileId),
          monitored: values.monitored,
          ...(releaseGroupMbId === null ? {} : { release_group_mb_id: releaseGroupMbId }),
        });
        return;
      default:
        return unreachable(pick, `Unknown add kind: ${JSON.stringify(pick)}`);
    }
  };

  return {
    add,
    unaddable: kind === "series" ? seriesTmdbId === null : kind === "artist" && artistMbId === null,
    pending: addMovie.isPending || addSeries.isPending || addArtist.isPending,
    failure: addMovie.error ?? addSeries.error ?? addArtist.error,
  };
}
