import type { BlocklistEntryView } from "@/lib/api";
import { MS_PER_SECOND, SECS_PER_DAY, upperFirst } from "@/lib/format";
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

/** The names a blocked release is searched by: its own, and the title it was grabbed for. */
export function blockedNames(entry: BlocklistEntryView): SearchedName {
  return { title: releaseName(entry), also: entry.target_title };
}

// The plain words for the reasons cider writes; any other reason shows as written.
const CAUSES: readonly { readonly test: RegExp; readonly label: string }[] = [
  { test: /^stalled/i, label: "Stalled, no progress" },
  { test: /a file in the album batch failed to transfer/i, label: "A file failed to transfer" },
  {
    test: /^(\d+ of \d+ files did not transfer|no file transferred)/i,
    label: "Soulseek batch failed to transfer",
  },
  { test: /^grab refused twice/i, label: "Refused twice when grabbed" },
  { test: /^download client reported an error/i, label: "The download client reported an error" },
  { test: /^download vanished/i, label: "Vanished from the download client" },
  { test: /matched no wanted episode/i, label: "Matched no wanted episode" },
  { test: /matched no track of its album/i, label: "Matched no track of its album" },
  { test: /holds no audio file/i, label: "Held no audio file cider imports" },
  { test: /holds no video file/i, label: "Held no video file cider imports" },
  { test: /movie file is too small/i, label: "Movie file too small for its runtime" },
  { test: /^deleted by operator$/i, label: "Deleted by you" },
];

/** The reason in plain words, or as written when cider does not know it. */
export function reasonLabel(reason: string): string {
  const cause = CAUSES.find(({ test }) => test.test(reason));
  return cause?.label ?? upperFirst(reason);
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
