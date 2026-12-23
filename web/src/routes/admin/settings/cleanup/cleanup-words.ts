import type { CleanupRunView, CleanupSettingsView } from "@/lib/api";
import type { CleanupMode } from "@/lib/cleanup";
import {
  formatBytes,
  formatCount,
  formatCountOf,
  formatList,
  formatUnixDayAt,
  lowerFirst,
  wholeDaysSince,
} from "@/lib/format";

export const MODE_LABELS = {
  off: "Off",
  report: "Report only",
  delete: "Delete watched",
} as const satisfies Record<CleanupMode, string>;

// `weekday` is 0 (Monday) through 6 (Sunday).
const WEEKDAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

function cadenceDay({ cadence, weekday }: CleanupSettingsView): string {
  if (cadence !== "weekly") return "Daily";
  const day = typeof weekday === "number" ? WEEKDAYS[weekday] : undefined;
  return day ? `Every ${day}` : "Weekly";
}

export function cadenceLead(settings: CleanupSettingsView): string {
  return `${cadenceDay(settings)} at`;
}

export function cadenceWord({ cadence }: CleanupSettingsView): string {
  return cadence === "weekly" ? "every week" : "every day";
}

export function runsSummary(settings: CleanupSettingsView): string {
  return `${cadenceLead(settings)} ${settings.schedule_time} · ${formatCount(settings.margin_hours)} h after the last watch`;
}

export function countsSummary(settings: CleanupSettingsView): string {
  const names = settings.watch_accounts
    .map((account) => account.name)
    .sort((a, b) => a.localeCompare(b));
  return names.length === 0
    ? "No account counts yet"
    : `${formatCount(settings.watch_quorum)} of ${formatList(names)} must have watched`;
}

/** When cleanup runs and how many accounts must have watched, on the phone's one line. */
export function phoneLine(settings: CleanupSettingsView): string {
  const when = `${cadenceDay(settings)} ${settings.schedule_time}`;
  const accounts = settings.watch_accounts.length;
  return accounts === 0
    ? when
    : `${when} · ${formatCount(settings.watch_quorum)} of ${formatCountOf(accounts, { one: "account", many: "accounts" })}`;
}

function reportSize(run: CleanupRunView): number {
  return run.report.movies.length + run.report.episodes.length;
}

function reportBytes(run: CleanupRunView): number {
  return (
    run.report.movies.reduce((sum, movie) => sum + movie.bytes, 0) +
    run.report.episodes.reduce((sum, episode) => sum + episode.bytes, 0)
  );
}

export function runOutcome(run: CleanupRunView): string {
  if (run.report.reason) {
    return `Stopped: ${run.report.reason}`;
  }
  const size = reportSize(run);
  if (size === 0) {
    return run.mode === "execute" ? "Deleted nothing" : "Found nothing to delete";
  }
  const items = `${formatCountOf(size, { one: "item", many: "items" })} · ${formatBytes(reportBytes(run))}`;
  return run.mode === "execute" ? `Deleted ${items}` : `Would delete ${items}`;
}

/** When a run last deleted something, or for how long none did; `runs` come newest first. */
export function runsHistory(runs: readonly CleanupRunView[], nowMs: number): string | null {
  const deleting = runs.find((run) => run.mode === "execute" && reportSize(run) > 0);
  if (deleting !== undefined) {
    return `Last deleted something ${lowerFirst(formatUnixDayAt(deleting.ran_at, nowMs))}`;
  }
  const oldest = runs.at(-1);
  if (oldest === undefined) {
    return null;
  }
  // The runs cover the oldest one's day through today.
  const days = formatCountOf(wholeDaysSince(oldest.ran_at, nowMs) + 1, {
    one: "day",
    many: "days",
  });
  return `Nothing deleted in the last ${days}`;
}

/** What the last run found, as a sentence; `runs` come newest first. */
export function lastRunFinding(runs: readonly CleanupRunView[]): string {
  const last = runs[0];
  if (last === undefined) {
    return "No run has happened yet.";
  }
  if (last.report.reason) {
    return "The last run stopped before it planned anything.";
  }
  const size = reportSize(last);
  if (size === 0) {
    return "The last run found nothing to delete.";
  }
  const items = formatCountOf(size, { one: "item", many: "items" });
  return last.mode === "execute"
    ? `The last run deleted ${items}.`
    : `The last run would have deleted ${items}.`;
}

function sameIds(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && [...a].sort().join() === [...b].sort().join();
}

/** The server's bar, null while the form holds other accounts or another rule than it was derived from. */
export function quorumOf(
  settings: CleanupSettingsView,
  ticked: readonly string[],
  rule: CleanupSettingsView["watch_quorum_rule"],
): number | null {
  const saved = settings.watch_accounts.map((account) => String(account.id));
  return sameIds(saved, ticked) && rule === settings.watch_quorum_rule
    ? settings.watch_quorum
    : null;
}
