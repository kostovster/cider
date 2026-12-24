export const GB = 1_000_000_000;

export const DAY_SECS = 86_400;

export function unixDaysFrom(now: Date, days: number): number {
  return Math.floor(now.getTime() / 1000) + days * DAY_SECS;
}

export function localDay(
  now: Date,
  { days, hours = 0, minutes = 0 }: { days: number; hours?: number; minutes?: number },
): string {
  return new Date(
    now.getFullYear(),
    now.getMonth(),
    now.getDate() + days,
    hours,
    minutes,
  ).toISOString();
}
