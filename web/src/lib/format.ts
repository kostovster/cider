import { isSameDay, startOfDay } from "@/lib/calendarDates";

const BYTE_UNITS = ["B", "KB", "MB", "GB", "TB"] as const;
const BYTE_STEP = 1000;
export const SECS_PER_MINUTE = 60;
export const SECS_PER_HOUR = 3600;
export const SECS_PER_DAY = 86400;
export const MS_PER_SECOND = 1000;
const PERCENT = 100;
// From this figure up a scaled size or rate drops its decimal: "284 MB", "1.2 MB".
const WHOLE_FROM = 100;
const MONTHS = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
] as const;

function byteExponent(bytes: number): number {
  return bytes <= 0
    ? 0
    : Math.min(Math.floor(Math.log(bytes) / Math.log(BYTE_STEP)), BYTE_UNITS.length - 1);
}

function scaledFigure(bytes: number, exp: number): string {
  const value = bytes / BYTE_STEP ** exp;
  return value >= WHOLE_FROM || exp === 0 ? Math.round(value).toString() : value.toFixed(1);
}

/** A size in decimal units: `30.7 MB`, `518 MB` (no decimal from 100 up), `1.6 GB`. */
export function formatBytes(bytes: number): string {
  if (bytes <= 0) {
    return "0 B";
  }
  const exp = byteExponent(bytes);
  return `${scaledFigure(bytes, exp)} ${BYTE_UNITS[exp] ?? "B"}`;
}

/** Done and total bytes in the total's unit: `284 of 471 MB`, `1.2 of 4.7 GB`. */
export function formatByteProgress({
  done,
  total,
}: {
  readonly done: number;
  readonly total: number;
}): string {
  const exp = byteExponent(total);
  return `${scaledFigure(done, exp)} of ${scaledFigure(total, exp)} ${BYTE_UNITS[exp] ?? "B"}`;
}

/** A transfer rate: `1.2 MB/s`, `340 KB/s`. */
export function formatRate(bytesPerSec: number): string {
  const exp = byteExponent(bytesPerSec);
  return `${scaledFigure(bytesPerSec, exp)} ${BYTE_UNITS[exp] ?? "B"}/s`;
}

/** Time left: `under a minute left`, `3 min left`, `2 h left`, `1 h 5 min left`. */
export function formatTimeLeft(secs: number): string {
  if (secs < SECS_PER_MINUTE) {
    return "under a minute left";
  }
  if (secs < SECS_PER_HOUR) {
    return `${Math.floor(secs / SECS_PER_MINUTE)} min left`;
  }
  const hours = Math.floor(secs / SECS_PER_HOUR);
  const minutes = Math.floor((secs % SECS_PER_HOUR) / SECS_PER_MINUTE);
  return minutes > 0 ? `${hours} h ${minutes} min left` : `${hours} h left`;
}

/** Whole days from `unixSecs` to `nowMs`; 0 for a time not yet past. */
export function wholeDaysSince(unixSecs: number, nowMs: number = Date.now()): number {
  return Math.max(0, Math.floor((nowMs / MS_PER_SECOND - unixSecs) / SECS_PER_DAY));
}

export function formatAge(unixSecs: number, nowMs: number = Date.now()): string {
  const delta = Math.max(0, Math.floor(nowMs / 1000) - unixSecs);
  if (delta < SECS_PER_HOUR) {
    return `${Math.floor(delta / SECS_PER_MINUTE)}m`;
  }
  if (delta < SECS_PER_DAY) {
    return `${Math.floor(delta / SECS_PER_HOUR)}h`;
  }
  return `${Math.floor(delta / SECS_PER_DAY)}d`;
}

// A month in a release's age: whole 30-day steps, so 210 days read "7 months".
const DAYS_PER_MONTH = 30;
const DAYS_PER_YEAR = 365;

/** `count` and its unit, plural unless one, with no thousands separator: "1 file", "1200 files". */
export function counted(count: number, unit: string): string {
  return `${count} ${unit}${count === 1 ? "" : "s"}`;
}

/** How long ago `unixSecs` was, in words: `under an hour`, `5 hours`, `7 months`, `2 years`. */
export function formatReleaseAge(unixSecs: number, nowMs: number = Date.now()): string {
  const delta = Math.max(0, Math.floor(nowMs / MS_PER_SECOND) - unixSecs);
  if (delta < SECS_PER_HOUR) {
    return "under an hour";
  }
  if (delta < SECS_PER_DAY) {
    return counted(Math.floor(delta / SECS_PER_HOUR), "hour");
  }
  const days = Math.floor(delta / SECS_PER_DAY);
  if (days < DAYS_PER_MONTH) {
    return counted(days, "day");
  }
  if (days < DAYS_PER_YEAR) {
    return counted(Math.floor(days / DAYS_PER_MONTH), "month");
  }
  return counted(Math.floor(days / DAYS_PER_YEAR), "year");
}

/**
 * Track / album length as `M:SS` (minutes uncapped, seconds zero-padded) from a
 * millisecond duration.
 */
export function formatDuration(ms: number): string {
  const totalSeconds = Math.max(0, Math.round(ms / 1000));
  const minutes = Math.floor(totalSeconds / SECS_PER_MINUTE);
  const seconds = totalSeconds % SECS_PER_MINUTE;
  return `${minutes}:${seconds.toString().padStart(2, "0")}`;
}

const HALF_YEAR_MS = 182 * SECS_PER_DAY * MS_PER_SECOND;

/**
 * A day as "6 Jan" in the viewer's time zone, with the year ("6 Jan 2025") only when it lies
 * more than half a year from now. An unparseable value is returned as is.
 */
export function formatDayMonth(rfc3339: string, nowMs: number = Date.now()): string {
  const date = new Date(rfc3339);
  if (Number.isNaN(date.getTime())) {
    return rfc3339;
  }
  const dayMonth = `${date.getDate()} ${MONTHS[date.getMonth()] ?? ""}`;
  return Math.abs(date.getTime() - nowMs) > HALF_YEAR_MS
    ? `${dayMonth} ${date.getFullYear()}`
    : dayMonth;
}

/** The day of a served release date as published, in UTC and with its year: "1 Jan 2027". */
export function formatUtcDay(rfc3339: string): string {
  const date = new Date(rfc3339);
  return `${date.getUTCDate()} ${MONTHS[date.getUTCMonth()] ?? ""} ${date.getUTCFullYear()}`;
}

/** A Unix time in seconds as a day: "1 Oct", with the year only when more than half a year away. */
export function formatUnixDayMonth(unixSecs: number, nowMs: number = Date.now()): string {
  return formatDayMonth(new Date(unixSecs * MS_PER_SECOND).toISOString(), nowMs);
}

const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;

/** A day as its short weekday and date: "Fri 13 Nov", with the year only when more than half a year away. */
export function formatDayHeading(date: Date, now: Date = new Date()): string {
  return `${WEEKDAYS[date.getDay()] ?? ""} ${formatDayMonth(date.toISOString(), now.getTime())}`;
}

/** A Unix time in seconds as a day with its weekday: "Mon 2 Nov", with the year only when more than half a year away. */
export function formatUnixWeekdayDay(unixSecs: number, nowMs: number = Date.now()): string {
  return formatDayHeading(new Date(unixSecs * MS_PER_SECOND), new Date(nowMs));
}

/** A Unix time in seconds as a day and a clock time: "Today at 05:00", "2 Nov at 17:47". */
export function formatUnixDayAt(unixSecs: number, nowMs: number = Date.now()): string {
  const day = isToday(unixSecs, nowMs) ? "Today" : formatUnixDayMonth(unixSecs, nowMs);
  return `${day} at ${formatClock(unixSecs)}`;
}

/** A length of time in seconds: "28 s", "1 min 28 s", "6 min", "2 h 5 min". */
export function formatElapsed(secs: number): string {
  const whole = Math.max(0, Math.floor(secs));
  if (whole < SECS_PER_MINUTE) {
    return `${whole} s`;
  }
  if (whole < SECS_PER_HOUR) {
    const minutes = Math.floor(whole / SECS_PER_MINUTE);
    const seconds = whole % SECS_PER_MINUTE;
    return seconds > 0 ? `${minutes} min ${seconds} s` : `${minutes} min`;
  }
  const hours = Math.floor(whole / SECS_PER_HOUR);
  const minutes = Math.floor((whole % SECS_PER_HOUR) / SECS_PER_MINUTE);
  return minutes > 0 ? `${hours} h ${minutes} min` : `${hours} h`;
}

/** A Unix time in seconds as the ISO 8601 instant a `<time dateTime>` carries. */
export function unixToIso(unixSecs: number): string {
  return new Date(unixSecs * MS_PER_SECOND).toISOString();
}

/** Whether a Unix time in seconds falls on the viewer's today. */
export function isToday(unixSecs: number, nowMs: number = Date.now()): boolean {
  return isSameDay(new Date(unixSecs * MS_PER_SECOND), new Date(nowMs));
}

/** A date as the viewer's 24-hour clock time: "09:14". */
export function formatClockOf(date: Date): string {
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

/** A Unix time in seconds as the viewer's 24-hour clock time: "09:14". */
export function formatClock(unixSecs: number): string {
  return formatClockOf(new Date(unixSecs * MS_PER_SECOND));
}

/** A Unix time in seconds as a day and a clock time: "Today 09:14", "13 Nov 09:14". */
export function formatUnixDayTime(unixSecs: number, nowMs: number = Date.now()): string {
  const day = isToday(unixSecs, nowMs) ? "Today" : formatUnixDayMonth(unixSecs, nowMs);
  return `${day} ${formatClock(unixSecs)}`;
}

/** A time as its clock time on now's day ("14:12"), "tomorrow 14:12" on the next, else its day ("6 Jan"). */
export function formatNearTime(rfc3339: string, nowMs: number = Date.now()): string {
  const date = new Date(rfc3339);
  const now = new Date(nowMs);
  const days = Math.round(
    (startOfDay(date).getTime() - startOfDay(now).getTime()) / (SECS_PER_DAY * MS_PER_SECOND),
  );
  const clock = formatClockOf(date);
  if (days === 0) {
    return clock;
  }
  return days === 1 ? `tomorrow ${clock}` : formatDayMonth(rfc3339, nowMs);
}

/** How long ago a Unix time in seconds was: "Just now", "5 min ago", "2 h ago", "Yesterday", "16 days ago". */
export function formatAgo(unixSecs: number, nowMs: number = Date.now()): string {
  const delta = Math.max(0, Math.floor(nowMs / MS_PER_SECOND) - unixSecs);
  if (delta < SECS_PER_MINUTE) {
    return "Just now";
  }
  if (delta < SECS_PER_HOUR) {
    return `${Math.floor(delta / SECS_PER_MINUTE)} min ago`;
  }
  if (delta < SECS_PER_DAY) {
    return `${Math.floor(delta / SECS_PER_HOUR)} h ago`;
  }
  const days = Math.floor(delta / SECS_PER_DAY);
  return days === 1 ? "Yesterday" : `${days} days ago`;
}

const COUNT_FORMAT = new Intl.NumberFormat("en");

/** A count with thousands separators: `2,539`. */
export function formatCount(count: number): string {
  return COUNT_FORMAT.format(count);
}

/** A count and its noun: `1 folder`, `2,539 folders`. */
export function formatCountOf(
  count: number,
  { one, many }: { readonly one: string; readonly many: string },
): string {
  return `${formatCount(count)} ${count === 1 ? one : many}`;
}

/** Names as a sentence lists them: `qBittorrent`, `qBittorrent and slskd`, `A, B and C`. */
export function formatList(names: readonly string[]): string {
  return names.length <= 1
    ? (names[0] ?? "")
    : `${names.slice(0, -1).join(", ")} and ${names.at(-1) ?? ""}`;
}

/** The parts not null or undefined, joined with " · ": `2026 · Animation · HD English`. */
export function dotJoin(parts: readonly (string | number | null | undefined)[]): string {
  return parts.filter((part) => part !== null && part !== undefined).join(" · ");
}

export function upperFirst(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export function lowerFirst(text: string): string {
  return text.charAt(0).toLowerCase() + text.slice(1);
}

/** A name's first letter past any leading space, upper-cased, as an avatar shows it ("A" for "alex"). */
export function initialOf(name: string): string {
  return name.trim().charAt(0).toUpperCase();
}

export function clamp01(value: number): number {
  return Math.min(1, Math.max(0, value));
}

/** An account role as a word; any role but `admin` reads as Household. */
export function formatRole(role: string): string {
  return role === "admin" ? "Admin" : "Household";
}

/** The last segment of a file path, either separator. */
export function fileName(path: string): string {
  const parts = path.split(/[/\\]/);
  return parts[parts.length - 1] || path;
}

/** A completion fraction as a whole percent, clamped to 0-100. */
export function wholePercent(fraction: number): number {
  return Math.round(clamp01(fraction) * PERCENT);
}
