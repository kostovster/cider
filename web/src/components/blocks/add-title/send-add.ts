import type { QueryClient } from "@tanstack/react-query";

import { albumOf, pickTitle, type AddLists } from "@/lib/addTitle";
import { api } from "@/lib/api";
import type { AlbumCandidateView, AlbumView, SeasonMonitorInput } from "@/lib/api";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { searchStartPhrase } from "@/lib/movieMeta";
import { albumAddedNotice } from "@/lib/musicMeta";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { unreachable } from "@/lib/utils";
import type { AddAnswers } from "@/components/blocks/add-title/answers";
import type { LibraryPlace } from "@/components/blocks/add-title/mark-in-library";
import type { AddPick } from "@/store/add-title";

const NO_SEASON: SeasonMonitorInput = "None";

/** A title now in the library, and what the notice says. */
export interface Added {
  readonly place: LibraryPlace;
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
    ? { place: { kind: "artist", id: artistId, artistId }, notice: `Added “${title}”` }
    : { place: { kind: "album", id: album.id, artistId }, notice: albumAddedNotice(album) };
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
        place: { kind: "movie", id: movie.id, artistId: null },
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
        place: { kind: "series", id: series.id, artistId: null },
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
            place: { kind: "artist", id: artist.id, artistId: artist.id },
            notice: searchedNow(artist.name, artist.monitored),
          }
        : newArtistsAlbum(queryClient, { artistId: artist.id, title: album.title });
    }
    default:
      return unreachable(pick, `Unknown add kind: ${JSON.stringify(pick)}`);
  }
}

/** A title the library already had, and where in words. */
export interface Held {
  readonly kind: "held";
  readonly place: LibraryPlace;
  readonly where: string;
}

/** An album the library lacks, of an artist it now has. */
export interface HeldArtist {
  readonly kind: "held_artist";
  readonly artistId: number;
  readonly releaseGroup: string;
}

async function albumMeanwhile(album: AlbumCandidateView): Promise<Held | HeldArtist | null> {
  const answer = await api.lookupAlbums(`${album.artist_name ?? ""} ${album.title}`.trim());
  const found = answer.find(({ mb_id }) => mb_id === album.mb_id);
  const artistId = found?.artist_id ?? null;
  if (found === undefined || artistId === null) {
    return null;
  }
  if (found.library === null) {
    return { kind: "held_artist", artistId, releaseGroup: album.mb_id };
  }
  const { artist } = await api.getArtist(artistId);
  return {
    kind: "held",
    // The artist who has it may be another than the pick names, so his id is not the pick's.
    place: { kind: "album", id: found.library.id, artistId: null },
    where: `in the library under ${artist.name}`,
  };
}

/** What the library came to have of the pick an add was refused for, or `null` when it cannot tell. */
export async function inLibraryMeanwhile(pick: AddPick): Promise<Held | HeldArtist | null> {
  const album = albumOf(pick);
  if (album !== null) {
    return albumMeanwhile(album);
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
  if (own === undefined) {
    return null;
  }
  const artistId = own.kind === "artist" ? own.id : null;
  return {
    kind: "held",
    place: { kind: own.kind, id: own.id, artistId },
    where: "in the library",
  };
}
