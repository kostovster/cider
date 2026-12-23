import type { LucideIcon } from "lucide-react";
import { ArrowUp, CircleCheck, Download, History as HistoryIcon, Trash2, X } from "lucide-react";

import type { EpisodeHistoryView, EpisodeView, SeasonDetailView, SeriesView } from "@/lib/api";
import {
  formatCountOf,
  formatDayHeading,
  formatDayMonth,
  formatList,
  upperFirst,
} from "@/lib/format";
import { qualityTierLabel } from "@/lib/movieMeta";
import { seasonName } from "@/lib/seasons";
import { BEST_QUALITY } from "@/lib/status/library";

/** An episode's short code: "S2E9". */
export function episodeCode(seasonNumber: number, episodeNumber: number): string {
  return `S${seasonNumber}E${episodeNumber}`;
}

/** The element id of an episode's row on its series' page. */
export function episodeRowId(episodeId: number): string {
  return `episode-${episodeId}`;
}

const STATUS_WORDS: Readonly<Record<string, string>> = {
  continuing: "Continuing",
  ended: "Ended",
  upcoming: "Upcoming",
};

/** The broadcast status as a word: "Continuing", "Ended", "Upcoming"; an unknown status as served. */
export function broadcastWord(status: string): string {
  return STATUS_WORDS[status] ?? status;
}

/** The episodes count with its noun: "1 episode", "20 episodes". */
export function episodesLabel(count: number): string {
  return formatCountOf(count, { one: "episode", many: "episodes" });
}

/**
 * An episode's air day: "Fri 13 Nov" for one still to air, "18 Sep" for one aired,
 * `null` when it has no date.
 */
export function airDay(episode: Pick<EpisodeView, "aired_at">, now: Date): string | null {
  if (!episode.aired_at) {
    return null;
  }
  const date = new Date(episode.aired_at);
  if (Number.isNaN(date.getTime())) {
    return null;
  }
  return date > now ? formatDayHeading(date, now) : formatDayMonth(episode.aired_at, now.getTime());
}

/** Whether a monitored episode is missing: it has aired, has no file and nothing is downloading it. */
export function isWanted(episode: Pick<EpisodeView, "monitored" | "state">): boolean {
  return episode.monitored && episode.state === "missing";
}

type Removal = NonNullable<EpisodeView["removal"]>;

/** How an episode's file went, on a phone row: "removed after watching", else "deleted 11 Dec". */
export function removalWord(removal: Removal, now: Date): string {
  return removal.after_watching
    ? "removed after watching"
    : `deleted ${formatDayMonth(removal.at, now.getTime())}`;
}

function removalNote(removal: Removal, now: Date): string {
  const day = formatDayMonth(removal.at, now.getTime());
  const words = `${removal.after_watching ? "removed after watching" : "deleted"} ${day}`;
  return removal.quality
    ? `Had ${qualityTierLabel(removal.quality)} · ${words}`
    : upperFirst(words);
}

/**
 * The line under an episode's title on the wide layout: how its file went ("Had WEB-DL 1080p
 * · deleted 11 Dec", "Had WEB-DL 1080p · removed after watching 23 Nov"), the best quality
 * cider stopped watching it at ("WEB-DL 1080p · best quality"), or the search for a better
 * copy ("Looking for a better copy"); `null` otherwise.
 */
export function episodeNote(
  episode: Pick<EpisodeView, "removal" | "best_quality_reached" | "quality" | "seeks_better_copy">,
  now: Date,
): string | null {
  if (episode.removal) {
    return removalNote(episode.removal, now);
  }
  if (episode.best_quality_reached) {
    return episode.quality ? `${qualityTierLabel(episode.quality)} · best quality` : BEST_QUALITY;
  }
  return episode.seeks_better_copy ? "Looking for a better copy" : null;
}

/**
 * The episode numbers as a phrase: "E8", "E8 to E10" for a run, else "E2, E5 and E8".
 * `numbers` is ascending and not empty.
 */
export function episodeRange(numbers: readonly number[]): string {
  const first = numbers[0];
  const last = numbers[numbers.length - 1];
  if (first === undefined || last === undefined || numbers.length === 1) {
    return `E${first ?? ""}`;
  }
  if (last - first === numbers.length - 1) {
    return `E${first} to E${last}`;
  }
  return formatList(numbers.map((n) => `E${n}`));
}

/**
 * What the header says is missing: "3 episodes of Season 1 missing" when the served count's
 * episodes are all wanted in one season, else "5 episodes missing".
 */
export function missingSentence({
  series,
  seasons,
  episodes,
}: {
  series: Pick<SeriesView, "missing_episodes">;
  seasons: readonly SeasonDetailView[];
  episodes: readonly EpisodeView[];
}): string | null {
  if (series.missing_episodes === 0) {
    return null;
  }
  const count = episodesLabel(series.missing_episodes);
  const wanted = episodes.filter(isWanted);
  const seasonIds = new Set(wanted.map((episode) => episode.season_id));
  const [only] = seasonIds;
  const season =
    seasonIds.size === 1 && wanted.length === series.missing_episodes
      ? seasons.find((s) => s.id === only)
      : undefined;
  return season ? `${count} of ${seasonName(season.number)} missing` : `${count} missing`;
}

export interface HistoryMeta {
  icon: LucideIcon;
  className: string;
  verb: string;
}

const HISTORY_META: Record<string, HistoryMeta> = {
  grabbed: { icon: Download, className: "text-status-downloading", verb: "Grabbed" },
  imported: { icon: CircleCheck, className: "text-status-available", verb: "Imported" },
  upgraded: { icon: ArrowUp, className: "text-status-available", verb: "Upgraded" },
  failed: { icon: X, className: "text-status-failed", verb: "Failed" },
  deleted: { icon: Trash2, className: "text-muted-foreground", verb: "Deleted" },
};

export function historyMeta(event: string): HistoryMeta {
  return (
    HISTORY_META[event] ?? { icon: HistoryIcon, className: "text-muted-foreground", verb: event }
  );
}

/**
 * A display-safe quality label for a history row. A stored tier name reads
 * through the shared tier labels (`WebDl1080p` → "WEB-DL 1080p"). A row whose
 * quality is a raw quality-model JSON object instead is reduced to its
 * `quality.name` (or dropped when unparseable), so a subtitle never shows a
 * JSON blob.
 */
export function historyQualityLabel(value: EpisodeHistoryView["quality"]): string | null {
  if (typeof value !== "string" || value.length === 0) {
    return null;
  }
  if (!value.trimStart().startsWith("{")) {
    return qualityTierLabel(value);
  }
  try {
    const parsed: unknown = JSON.parse(value);
    if (
      parsed !== null &&
      typeof parsed === "object" &&
      "quality" in parsed &&
      parsed.quality !== null &&
      typeof parsed.quality === "object" &&
      "name" in parsed.quality &&
      typeof parsed.quality.name === "string" &&
      parsed.quality.name.length > 0
    ) {
      return parsed.quality.name;
    }
  } catch {
    return null;
  }
  return null;
}
