import type { DayOutcomeView, TitleDayView } from "@/lib/api";
import { triedSentence } from "@/lib/failure-reasons";
import { dotJoin, formatCount } from "@/lib/format";
import { trackCountLabel } from "@/lib/musicMeta";
import { seasonName } from "@/lib/seasons";
import { episodeCode } from "@/lib/seriesMeta";
import type { StatusTone } from "@/lib/status/chip";
import { titlePath } from "@/lib/titlePath";
import { unreachable } from "@/lib/utils";

interface DayOutcome {
  readonly word: string;
  readonly tone: StatusTone;
}

export const DAY_OUTCOMES: Readonly<Record<DayOutcomeView, DayOutcome>> = {
  imported: { word: "Imported", tone: "available" },
  upgraded: { word: "Upgraded", tone: "available" },
  looking: { word: "Still looking", tone: "missing" },
  got_nothing: { word: "Got nothing", tone: "off" },
  arrived_later: { word: "Arrived later", tone: "off" },
};

function seriesSubject(day: TitleDayView): string {
  if (day.count > 1) {
    return `${day.title} · ${formatCount(day.count)} episodes`;
  }
  if (day.seasonNumber === null) {
    return day.title;
  }
  if (day.episodeNumber === null) {
    return `${day.title} ${seasonName(day.seasonNumber).toLowerCase()}`;
  }
  return dotJoin([
    `${day.title} ${episodeCode(day.seasonNumber, day.episodeNumber)}`,
    day.episodeTitle,
  ]);
}

/** The title a day is about: artist and album, an episode's code and title, a season, a count. */
export function daySubject(day: TitleDayView): string {
  switch (day.mediaType) {
    case "movie":
      return day.title;
    case "series":
      return seriesSubject(day);
    case "album":
      return dotJoin([day.artist, day.title]);
    default:
      return unreachable(day.mediaType, `unknown media: ${String(day.mediaType)}`);
  }
}

function arrivedTracks({ mediaType, count }: TitleDayView): string | null {
  if (mediaType !== "album") {
    return null;
  }
  return count === 1 ? "1 song" : trackCountLabel(count);
}

function triesBefore(failed: number): string | null {
  if (failed === 0) {
    return null;
  }
  return failed === 1 ? "second try" : `${formatCount(failed + 1)} tries`;
}

/**
 * The line under a day's title: how many tracks came and at which try, or how many copies
 * were tried and why none served; `null` with nothing to add.
 */
export function dayDetail(day: TitleDayView): string | null {
  return day.count > 0
    ? dotJoin([arrivedTracks(day), triesBefore(day.copies)]) || null
    : triedSentence(day.copies, day.reasons);
}

/** The page of the title a day is about, opened on its one episode. */
export function dayRoute({ mediaType, titleId, episodeId }: TitleDayView): string {
  return mediaType === "series"
    ? titlePath("series", titleId, episodeId === null ? {} : { episode: episodeId })
    : titlePath(mediaType, titleId);
}
