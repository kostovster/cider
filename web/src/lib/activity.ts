import type { ActivityEntryView, ActivityKindView } from "@/lib/api";
import { seasonName } from "@/lib/seasons";
import { episodeCode } from "@/lib/seriesMeta";
import type { StatusTone } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";

interface ActivityOutcome {
  readonly word: string;
  readonly tone: StatusTone;
}

export const ACTIVITY_OUTCOMES: Readonly<Record<ActivityKindView, ActivityOutcome>> = {
  grabbed: { word: "Grabbed", tone: "downloading" },
  imported: { word: "Imported", tone: "available" },
  upgraded: { word: "Upgraded", tone: "available" },
  failed: { word: "Failed", tone: "failed" },
  deleted: { word: "Deleted", tone: "off" },
  auto_unmonitored: { word: "Stopped watching", tone: "off" },
};

/** The title an entry is about: artist and album, an episode code and title, a season, a count. */
export function activitySubject(entry: ActivityEntryView): string {
  if (entry.mediaType === "album") {
    return entry.artist ? `${entry.artist} · ${entry.title}` : entry.title;
  }
  if (entry.mediaType === "series") {
    if (entry.count > 1) {
      return `${entry.title} · ${entry.count} episodes`;
    }
    if (entry.seasonNumber != null && entry.episodeNumber != null) {
      const code = `${entry.title} ${episodeCode(entry.seasonNumber, entry.episodeNumber)}`;
      return entry.episodeTitle ? `${code} · ${entry.episodeTitle}` : code;
    }
    if (entry.seasonNumber != null) {
      return `${entry.title} ${seasonName(entry.seasonNumber).toLowerCase()}`;
    }
  }
  return entry.title;
}

/** The muted second line: a failure's reason, an album's track count, or a release that differs from the title. */
export function activityDetail(entry: ActivityEntryView): string | null {
  if (entry.kind === "failed" && entry.reason) {
    return entry.reason;
  }
  if (entry.mediaType === "album" && entry.count > 1) {
    return `${entry.count} tracks`;
  }
  if (entry.release && entry.release !== entry.title) {
    return entry.release;
  }
  return null;
}

/**
 * The detail page an entry links to; `null` for a grab with no library title
 * or a movie cleanup removed.
 */
export function activityRoute(entry: ActivityEntryView): string | null {
  if (entry.titleId == null) {
    return null;
  }
  switch (entry.mediaType) {
    case "movie":
      return titlePath("movie", entry.titleId);
    case "series":
      return titlePath(
        "series",
        entry.titleId,
        entry.episodeId != null ? { episode: entry.episodeId } : {},
      );
    case "album":
      return titlePath("album", entry.titleId);
    case null:
      return null;
    default: {
      const exhaustive: never = entry.mediaType;
      return exhaustive;
    }
  }
}
