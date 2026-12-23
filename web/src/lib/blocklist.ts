import type { BlocklistEntryView } from "@/lib/api";
import { dotJoin, MS_PER_SECOND, SECS_PER_DAY } from "@/lib/format";
import type { SearchedName } from "@/lib/names";

const MS_PER_DAY = SECS_PER_DAY * MS_PER_SECOND;

/** Whether the entry lifts on its own once its time is up. */
export function expires(entry: BlocklistEntryView): boolean {
  return entry.kind === "temporary";
}

/** The blocked release's title, or its id when none was recorded. */
export function releaseName(entry: BlocklistEntryView): string {
  return entry.title ?? entry.release_id;
}

/** The title the release was grabbed for, an album's led by its artist; `null` when none is named. */
export function targetName(entry: BlocklistEntryView): string | null {
  return entry.target_title == null ? null : dotJoin([entry.target_artist, entry.target_title]);
}

/** The names a blocked release is searched by: its own, and the title it was grabbed for. */
export function blockedNames(entry: BlocklistEntryView): SearchedName {
  return { title: releaseName(entry), also: targetName(entry) };
}

/** How many days an expiring entry lasts, read off the entries; `null` when none expires. */
export function expiryDays(entries: readonly BlocklistEntryView[]): number | null {
  const entry = entries.find((candidate) => expires(candidate) && candidate.expires_at != null);
  return entry?.expires_at == null
    ? null
    : Math.round((entry.expires_at - entry.blocklisted_at) / SECS_PER_DAY);
}

/** When an expiring entry lifts ("Expires in 13 days"), or `null` for one that stays. */
export function expiryLine(entry: BlocklistEntryView, nowMs: number = Date.now()): string | null {
  if (entry.expires_at == null) {
    return null;
  }
  const days = Math.ceil((entry.expires_at * MS_PER_SECOND - nowMs) / MS_PER_DAY);
  if (days <= 0) {
    return "Expires now";
  }
  return days === 1 ? "Expires within a day" : `Expires in ${days} days`;
}
