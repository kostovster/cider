/**
 * Dependency-free local-time date math for the calendar: fetch windows in whole
 * local days and day keys. Window bounds are
 * RFC3339 strings, inclusive start and exclusive end, as `GET /api/calendar` reads them.
 */

/** An inclusive-start / exclusive-end window, as RFC3339 strings for the API. */
export interface DateWindow {
  start: string;
  end: string;
}

/** Local midnight of the given date, as a fresh `Date` (no mutation of the input). */
export function startOfDay(date: Date): Date {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate());
}

/** `date` shifted by `days` (may be negative), at local midnight. */
export function addDays(date: Date, days: number): Date {
  const next = startOfDay(date);
  next.setDate(next.getDate() + days);
  return next;
}

/**
 * The API window from the local midnight `fromDays` days after `now`'s day to the
 * midnight `toDays` days after it (negative for days before).
 */
export function dayWindow(
  { fromDays, toDays }: { readonly fromDays: number; readonly toDays: number },
  now: Date = new Date(),
): DateWindow {
  return {
    start: addDays(now, fromDays).toISOString(),
    end: addDays(now, toDays).toISOString(),
  };
}

/** Whether two dates fall on the same local calendar day. */
export function isSameDay(a: Date, b: Date): boolean {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

/** The local calendar day of `date` as `YYYY-MM-DD`, for grouping by day. */
export function dayKey(date: Date): string {
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${date.getFullYear()}-${month}-${day}`;
}
