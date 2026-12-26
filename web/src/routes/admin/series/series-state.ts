import type {
  EpisodeHistoryView,
  EpisodeView,
  SeasonDetailView,
  SeriesRefreshView,
  SeriesView,
} from "@/lib/api";
import { failureLabel } from "@/lib/failure-reasons";
import { formatDayHeading } from "@/lib/format";
import {
  SEASON_PICK_REPLACES,
  SERIES_PICK_REPLACES,
  episodeReleasesSubject,
  pickReplaces,
} from "@/lib/releaseHeading";
import { SPECIALS, seasonName } from "@/lib/seasons";
import { episodeCode, historyMeta, historyQualityLabel, isWanted } from "@/lib/seriesMeta";
import type { HistoryEntry } from "@/components/blocks/history-feed";
import type { ReleaseTarget } from "@/components/blocks/release-picker";

/** The seasons newest first, the specials last. */
export function seasonOrder(seasons: readonly SeasonDetailView[]): SeasonDetailView[] {
  const rank = (season: SeasonDetailView) => (season.number === SPECIALS ? -1 : season.number);
  return [...seasons].sort((a, b) => rank(b) - rank(a));
}

/** One season's episodes by number. */
export function seasonEpisodes(episodes: readonly EpisodeView[], seasonId: number): EpisodeView[] {
  return episodes
    .filter((episode) => episode.season_id === seasonId)
    .sort((a, b) => a.number - b.number);
}

/**
 * The season the page opens: the linked episode's, else the one airing next, else the newest
 * with a wanted episode, else the newest with a file, else the newest; `undefined` without seasons.
 */
export function openSeasonId({
  series,
  newestFirst,
  episodes,
  linkedEpisodeId,
}: {
  series: SeriesView;
  newestFirst: readonly SeasonDetailView[];
  episodes: readonly EpisodeView[];
  linkedEpisodeId: number | null;
}): number | undefined {
  const linked = episodes.find((episode) => episode.id === linkedEpisodeId)?.season_id;
  if (linked !== undefined) {
    return linked;
  }
  const wanted = new Set(episodes.filter(isWanted).map((episode) => episode.season_id));
  const open =
    newestFirst.find((season) => season.number === series.next_airing?.season_number) ??
    newestFirst.find((season) => wanted.has(season.id)) ??
    newestFirst.find((season) => season.downloaded_episodes > 0) ??
    newestFirst[0];
  return open?.id;
}

/**
 * What is to come: "S2E9 airs Fri 13 Nov" until it has aired, else "Season 5 announced, no date
 * yet"; `null` with nothing dated or announced.
 */
export function comingWords(series: SeriesView, now: Date): string | null {
  const next = series.next_airing;
  if (next && new Date(next.at) > now) {
    return `${episodeCode(next.season_number, next.episode_number)} airs ${formatDayHeading(new Date(next.at), now)}`;
  }
  return series.announced_season === null
    ? null
    : `${seasonName(series.announced_season)} announced, no date yet`;
}

/** The line under the "Releases" dialog: the season's packs or the episode it lists, else the series. */
export function pickerSubject({
  series,
  seasons,
  episodes,
  target,
}: {
  series: SeriesView;
  seasons: readonly SeasonDetailView[];
  episodes: readonly EpisodeView[];
  target: ReleaseTarget | null;
}): string {
  if (target?.kind === "season") {
    return `${series.title} · ${seasonName(target.seasonNumber).toLowerCase()} packs`;
  }
  if (target?.kind === "episode") {
    const episode = episodes.find((e) => e.id === target.episodeId);
    const season = seasons.find((s) => s.id === episode?.season_id);
    if (episode && season) {
      return episodeReleasesSubject({ series, seasonNumber: season.number, episode });
    }
  }
  return series.title;
}

/** What a pick does to the files the target holds; `undefined` when it holds none. */
export function pickerReplaces({
  seasons,
  episodes,
  target,
}: {
  seasons: readonly SeasonDetailView[];
  episodes: readonly EpisodeView[];
  target: ReleaseTarget | null;
}): string | undefined {
  if (target?.kind === "episode") {
    const episode = episodes.find((e) => e.id === target.episodeId);
    return episode?.has_file ? pickReplaces(episode.quality) : undefined;
  }
  if (target?.kind === "season") {
    const season = seasons.find((s) => s.number === target.seasonNumber);
    return season && season.downloaded_episodes > 0 ? SEASON_PICK_REPLACES : undefined;
  }
  return seasons.some((s) => s.downloaded_episodes > 0) ? SERIES_PICK_REPLACES : undefined;
}

/**
 * A history row as the feed shows it: the event and its episode, with its release and its
 * quality or failure on the wide layout; the event and the episode's code alone on the phone.
 */
export function historyEntry(
  row: EpisodeHistoryView,
  {
    episodesById,
    seasonsById,
    phone,
  }: {
    episodesById: ReadonlyMap<number, EpisodeView>;
    seasonsById: ReadonlyMap<number, SeasonDetailView>;
    phone: boolean;
  },
): HistoryEntry {
  const meta = historyMeta(row.event);
  const episode = episodesById.get(row.episode_id);
  const season = episode ? seasonsById.get(episode.season_id) : undefined;
  const code = episode && season ? episodeCode(season.number, episode.number) : null;
  const heading = [meta.verb, code].filter(Boolean).join(" ");
  return {
    id: row.id,
    icon: meta.icon,
    iconClassName: meta.className,
    title: episode?.title && !phone ? `${heading} · ${episode.title}` : heading,
    release: phone ? null : (row.release_title ?? null),
    detail: phone
      ? null
      : row.error == null
        ? historyQualityLabel(row.quality)
        : failureLabel(row.error),
    at: row.created_at,
  };
}

/** What a metadata refresh found: "Metadata refreshed: 1 new season, 8 new episodes". */
export function refreshMessage(result: SeriesRefreshView): string {
  const parts = [
    result.new_seasons > 0
      ? `${result.new_seasons} new season${result.new_seasons === 1 ? "" : "s"}`
      : null,
    result.new_episodes > 0
      ? `${result.new_episodes} new episode${result.new_episodes === 1 ? "" : "s"}`
      : null,
  ].filter((part): part is string => part !== null);
  return parts.length === 0 ? "Metadata refreshed" : `Metadata refreshed: ${parts.join(", ")}`;
}
