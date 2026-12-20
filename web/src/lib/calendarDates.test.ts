import { describe, expect, it } from "vitest";

import { addDays, dayKey, dayWindow, isSameDay, startOfDay } from "@/lib/calendarDates";

const MS_PER_DAY = 86_400_000;

describe("calendarDates", () => {
  it("startOfDay strips the time component", () => {
    const midnight = startOfDay(new Date(2024, 5, 12, 15, 30, 45));
    expect(midnight.getHours()).toBe(0);
    expect(midnight.getDate()).toBe(12);
  });

  it("addDays shifts by whole local days from midnight", () => {
    const next = addDays(new Date(2024, 5, 12, 23, 30), 3);
    expect(next.getDate()).toBe(15);
    expect(next.getHours()).toBe(0);
  });

  it("dayWindow spans whole local days from today's midnight, exclusive end", () => {
    const now = new Date(2024, 5, 12, 15, 30); // Wednesday afternoon
    const window = dayWindow({ fromDays: -7, toDays: 28 }, now);
    expect(window.start).toBe(new Date(2024, 5, 5).toISOString());
    expect(window.end).toBe(new Date(2024, 6, 10).toISOString());
    expect(Math.round((Date.parse(window.end) - Date.parse(window.start)) / MS_PER_DAY)).toBe(35);
  });

  it("dayWindow defaults `now` to today", () => {
    expect(dayWindow({ fromDays: 0, toDays: 1 }).start).toBe(startOfDay(new Date()).toISOString());
  });

  it("dayKey names the local day", () => {
    expect(dayKey(new Date(2026, 10, 6, 23, 59))).toBe("2026-11-06");
    expect(dayKey(new Date(2026, 0, 1))).toBe("2026-01-01");
  });

  it("isSameDay ignores the time component", () => {
    expect(isSameDay(new Date(2024, 5, 12, 1), new Date(2024, 5, 12, 23))).toBe(true);
    expect(isSameDay(new Date(2024, 5, 12), new Date(2024, 5, 13))).toBe(false);
  });
});
