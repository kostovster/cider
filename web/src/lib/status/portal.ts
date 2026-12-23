import {
  formatCount,
  formatCountOf,
  formatDayHeading,
  formatDayMonth,
  upperFirst,
} from "@/lib/format";
import type {
  EpisodesReadyView,
  MovieBrowseDetailView,
  MovieCardView,
  SeriesBrowseDetailView,
} from "@/lib/requestApi";
import { chip, type ChipStatus, type Entry } from "@/lib/status/chip";
import {
  AWAITED_RELEASE,
  EPISODES,
  IN_CINEMAS,
  inCinemasSince,
  percentSuffix,
} from "@/lib/status/library";

/** The chip of a movie's portal page while it is out in cinemas alone: "In cinemas since 18 Dec". */
export function inCinemasChip(since: string, nowMs: number = Date.now()): ChipStatus {
  return chip(IN_CINEMAS.tone, inCinemasSince(since, nowMs));
}

/**
 * A movie's next release: "Digital release on 19 Jan", or "No release date yet" while none is
 * known; `null` once every known one is out.
 */
export function nextReleaseText(
  next: MovieBrowseDetailView["next_release"],
  nowMs: number = Date.now(),
): string | null {
  if (next === null) {
    return null;
  }
  return next.release === null || next.on === null
    ? "No release date yet"
    : `${upperFirst(AWAITED_RELEASE[next.release])} on ${formatDayMonth(next.on, nowMs)}`;
}

export function readyText({ ready, aired }: Pick<EpisodesReadyView, "ready" | "aired">): string {
  const count = ready === aired ? "" : `${formatCount(ready)} of `;
  return `${count}${formatCountOf(aired, EPISODES)} ready`;
}

/**
 * When the next episode airs: "Next one Fri 25 Dec", or "Starts Fri 25 Dec" before the first;
 * `null` while none is dated.
 */
export function nextEpisodeText(
  { aired, next_airs_at: next }: Pick<EpisodesReadyView, "aired" | "next_airs_at">,
  nowMs: number = Date.now(),
): string | null {
  return next === null
    ? null
    : `${aired > 0 ? "Next one" : "Starts"} ${formatDayHeading(new Date(next), new Date(nowMs))}`;
}

/** The chip of what can be watched of a series or a season; `null` while nothing can. */
export function episodesReadyChip(episodes: EpisodesReadyView | null): ChipStatus | null {
  return episodes === null || episodes.ready === 0 ? null : chip("available", readyText(episodes));
}

const PORTAL_STATE = {
  have: { tone: "available", word: "In library" },
  partial: { tone: "available", word: "In library" },
  downloading: { tone: "downloading", word: "Downloading" },
  requested: { tone: "upcoming", word: "Requested" },
  in_library: { tone: "upcoming", word: "Coming" },
  missing: null,
} as const satisfies Record<MovieCardView["state"], Entry | null>;

/**
 * The chip of a portal title's served state, or `null` for a title with nothing to say. The
 * caller's own request reads You requested; `download_progress` adds the percent to
 * Downloading; a series held in part says how much, "8 of 9 ready".
 */
export function portalChip(
  title: Pick<MovieCardView, "state" | "requested_by_me" | "download_progress" | "episodes">,
): ChipStatus | null {
  const entry = PORTAL_STATE[title.state];
  if (entry === null) {
    return null;
  }
  if (title.state === "partial" && title.episodes !== null) {
    const { ready, aired } = title.episodes;
    return chip(entry.tone, `${formatCount(ready)} of ${formatCount(aired)} ready`);
  }
  if (title.state === "requested" && title.requested_by_me) {
    return chip(entry.tone, "You requested");
  }
  const percent = title.state === "downloading" ? percentSuffix(title.download_progress) : "";
  return chip(entry.tone, `${entry.word}${percent}`);
}

/**
 * The state of a portal series with no season left open: its title's chip, or Coming for
 * one served `missing`, every season of which then still wants an episode.
 */
export function closedSeriesChip(
  series: Pick<
    SeriesBrowseDetailView,
    "state" | "requested_by_me" | "download_progress" | "episodes"
  >,
): ChipStatus {
  return portalChip(series) ?? chip(PORTAL_STATE.in_library.tone, PORTAL_STATE.in_library.word);
}

/**
 * The note of a season in the portal series detail's season list, or `null` for a season with
 * nothing to say: how many of its episodes are ready, Requested, or Coming for a season that
 * still wants an episode.
 */
export function portalSeasonChip(
  season: Pick<
    SeriesBrowseDetailView["season_states"][number],
    "episodes" | "requested" | "wanted"
  >,
): ChipStatus | null {
  const ready = episodesReadyChip(season.episodes);
  if (ready !== null) {
    return ready;
  }
  if (season.requested) {
    return chip(PORTAL_STATE.requested.tone, PORTAL_STATE.requested.word);
  }
  if (season.wanted) {
    return chip(PORTAL_STATE.in_library.tone, PORTAL_STATE.in_library.word);
  }
  return null;
}
