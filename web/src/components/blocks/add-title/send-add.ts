import type { QueryClient } from "@tanstack/react-query";

import { albumOf, pickTitle, type AddLists } from "@/lib/addTitle";
import { api } from "@/lib/api";
import type { AlbumCandidateView, AlbumView, SeasonMonitorInput } from "@/lib/api";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { searchStartPhrase } from "@/lib/movieMeta";
import { albumAddedNotice } from "@/lib/musicMeta";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { titlePath } from "@/lib/titlePath";
import { unreachable } from "@/lib/utils";
import type { AddAnswers } from "@/components/blocks/add-title/answers";
import type { AddPick } from "@/store/add-title";

const NO_SEASON: SeasonMonitorInput = "None";

/** A title now in the library: its page, and what the notice says. */
export interface Added {
  readonly path: string;
  readonly notice: string;
}

/** The folders and profiles an add of the pick chooses from. */
export function listsFor(pick: AddPick, all: AddLists): AddLists {
  const media = TITLE_LIBRARY[pick.kind];
  return {
    rootFolders: all.rootFolders.filter((folder) => folder.media_type === media),
    profiles: all.profiles.filter((profile) => profile.media_type === media),
    metadataProfiles: all.metadataProfiles,
  };
}

/** Reads those lists, from the page's cache while they are fresh. */
export async function readLists(queryClient: QueryClient, pick: AddPick): Promise<AddLists> {
  const [rootFolders, profiles, metadataProfiles] = await Promise.all([
    queryClient.fetchQuery(queries.rootFolders()),
    queryClient.fetchQuery(queries.qualityProfiles()),
    pick.kind === "artist" ? queryClient.fetchQuery(queries.metadataProfiles()) : [],
  ]);
  return listsFor(pick, { rootFolders, profiles, metadataProfiles });
}

function searchedNow(title: string, monitored: boolean): string {
  return monitored ? `Added “${title}”, searching now` : `Added “${title}”`;
}

// The add monitors the picked album alone, and answers the artist.
async function newArtistsAlbum(
  queryClient: QueryClient,
  { artistId, title }: { artistId: number; title: string },
): Promise<Added> {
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
  return album === undefined
    ? { path: titlePath("artist", artistId), notice: `Added “${title}”` }
    : { path: titlePath("album", album.id), notice: albumAddedNotice(album) };
}

/** Adds a title of no artist the library holds; the server starts its search itself. */
export async function sendAdd(
  queryClient: QueryClient,
  { pick, answers }: { pick: AddPick; answers: AddAnswers },
): Promise<Added> {
  const placement = {
    root_folder_id: Number(answers.rootFolder),
    quality_profile_id: Number(answers.qualityProfile),
  };
  switch (pick.kind) {
    case "movie": {
      const movie = await api.addMovie({
        tmdb_id: pick.candidate.tmdb_id,
        ...placement,
        monitored: true,
      });
      return {
        path: titlePath("movie", movie.id),
        notice: `Added “${movie.title}”, ${searchStartPhrase(movie)}`,
      };
    }
    case "series": {
      const { tmdb_id } = pick.candidate;
      if (tmdb_id == null) {
        throw new Error("a series without a TMDB id is never sent");
      }
      const series = await api.addSeries({
        tmdb_id,
        ...placement,
        season_monitor: answers.seasons,
        monitored: answers.seasons !== NO_SEASON,
      });
      return {
        path: titlePath("series", series.id),
        notice: searchedNow(series.title, series.monitored),
      };
    }
    case "artist": {
      const album = albumOf(pick);
      const artistMbId =
        "release_type" in pick.candidate ? album?.artist_mb_id : pick.candidate.mb_id;
      if (!artistMbId) {
        throw new Error("an album without an artist is never sent");
      }
      const artist = await api.addArtist({
        mb_id: artistMbId,
        ...placement,
        metadata_profile_id: Number(answers.albumTypes),
        monitored: true,
        ...(album === null ? {} : { release_group_mb_id: album.mb_id }),
      });
      return album === null
        ? {
            path: titlePath("artist", artist.id),
            notice: searchedNow(artist.name, artist.monitored),
          }
        : newArtistsAlbum(queryClient, { artistId: artist.id, title: album.title });
    }
    default:
      return unreachable(pick, `Unknown add kind: ${JSON.stringify(pick)}`);
  }
}

async function albumInLibrary(album: AlbumCandidateView) {
  const found = await api.lookupAlbums(`${album.artist_name ?? ""} ${album.title}`.trim());
  const artistId = found.find(({ mb_id }) => mb_id === album.mb_id)?.artist_id ?? null;
  if (artistId === null) {
    return null;
  }
  const { artist, albums } = await api.getArtist(artistId);
  const own = albums.find(({ mb_id }) => mb_id === album.mb_id);
  return {
    path: own === undefined ? titlePath("artist", artistId) : titlePath("album", own.id),
    where: `in the library under ${artist.name}`,
  };
}

/** Where the library has the title an add was refused for, or `null` when it cannot tell. */
export async function inLibraryMeanwhile(pick: AddPick) {
  const album = albumOf(pick);
  if (album !== null) {
    return albumInLibrary(album);
  }
  const hits = await api.searchLibrary(pickTitle(pick));
  const own = hits
    .map(({ title }) => title)
    .find((title) =>
      title.kind === "artist"
        ? pick.kind === "artist" && title.mb_id === pick.candidate.mb_id
        : title.kind !== "album" &&
          pick.kind === title.kind &&
          title.tmdb_id === pick.candidate.tmdb_id,
    );
  return own === undefined ? null : { path: titlePath(own.kind, own.id), where: "in the library" };
}
