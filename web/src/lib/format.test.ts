import { describe, expect, it } from "vitest";

import {
  dotJoin,
  fileName,
  formatAgo,
  formatReleaseAge,
  formatByteProgress,
  formatBytes,
  formatCount,
  formatCountOf,
  formatList,
  formatDayHeading,
  formatDayMonth,
  formatNearTime,
  formatRate,
  formatRole,
  formatTimeLeft,
  formatUnixDayMonth,
  formatUnixDayTime,
  formatUnixDayAt,
  formatUnixWeekdayDay,
  formatElapsed,
  formatClock,
  formatClockOf,
  initialOf,
  isToday,
  lowerFirst,
  unixToIso,
  upperFirst,
  wholeDaysSince,
  wholePercent,
} from "@/lib/format";

describe("formatBytes", () => {
  it("formats sizes in decimal (SI) units", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1_000)).toBe("1.0 KB");
    expect(formatBytes(1_500_000_000)).toBe("1.5 GB");
    expect(formatBytes(1_400_000_000_000)).toBe("1.4 TB");
  });

  it("drops the decimal from 100 up, as the mockups write sizes", () => {
    expect(formatBytes(30_700_000)).toBe("30.7 MB");
    expect(formatBytes(99_900_000)).toBe("99.9 MB");
    expect(formatBytes(518_000_000)).toBe("518 MB");
    expect(formatBytes(543_000_000_000)).toBe("543 GB");
    expect(formatBytes(512)).toBe("512 B");
  });
});

describe("formatDayMonth", () => {
  const nowMs = Date.parse("2026-11-13T18:00:00");

  it("leaves the year off a day within half a year, either side of the new year", () => {
    expect(formatDayMonth("2027-01-06T00:00:00", nowMs)).toBe("6 Jan");
    expect(formatDayMonth("2026-06-01T00:00:00", nowMs)).toBe("1 Jun");
  });

  it("adds the year to a day further away", () => {
    expect(formatDayMonth("2025-11-13T00:00:00", nowMs)).toBe("13 Nov 2025");
    expect(formatDayMonth("2027-06-01T00:00:00", nowMs)).toBe("1 Jun 2027");
  });

  it("returns an unparseable value unchanged", () => {
    expect(formatDayMonth("not a date", nowMs)).toBe("not a date");
  });
});

describe("formatCount", () => {
  it("groups thousands with commas", () => {
    expect([0, 999, 2539, 1234567].map(formatCount)).toEqual(["0", "999", "2,539", "1,234,567"]);
  });
});

describe("formatCountOf", () => {
  it("takes the singular noun for one and the plural otherwise", () => {
    expect([0, 1, 2539].map((n) => formatCountOf(n, { one: "folder", many: "folders" }))).toEqual([
      "0 folders",
      "1 folder",
      "2,539 folders",
    ]);
  });
});

describe("formatList", () => {
  it("joins names with commas and a final and", () => {
    expect(
      [[], ["qBittorrent"], ["qBittorrent", "slskd"], ["A", "B", "C"]].map(formatList),
    ).toEqual(["", "qBittorrent", "qBittorrent and slskd", "A, B and C"]);
  });
});

describe("dotJoin", () => {
  it("joins the parts with a middle dot, dropping null and undefined", () => {
    expect(dotJoin(["Series", null, "alex", undefined, "2 h ago"])).toBe("Series · alex · 2 h ago");
  });

  it("writes a number as its digits", () => {
    expect(dotJoin([2026, "Animation"])).toBe("2026 · Animation");
  });

  it("is empty for no parts", () => {
    expect(dotJoin([])).toBe("");
    expect(dotJoin([null, undefined])).toBe("");
  });
});

describe("upperFirst", () => {
  it("capitalises the first letter only, and leaves empty text empty", () => {
    expect(upperFirst("artist matches the folder")).toBe("Artist matches the folder");
    expect(upperFirst("RuTracker")).toBe("RuTracker");
    expect(upperFirst("")).toBe("");
  });
});

describe("lowerFirst", () => {
  it("lowers the first letter only, and leaves empty text empty", () => {
    expect(lowerFirst("Today at 05:00")).toBe("today at 05:00");
    expect(lowerFirst("5 min ago")).toBe("5 min ago");
    expect(lowerFirst("")).toBe("");
  });
});

describe("initialOf", () => {
  it("upper-cases a name's first letter past any leading space", () => {
    expect(initialOf("alex")).toBe("A");
    expect(initialOf("  kim")).toBe("K");
    expect(initialOf("")).toBe("");
  });
});

describe("formatRole", () => {
  it("reads admin as Admin and any other role as Household", () => {
    expect(["admin", "user", "editor"].map(formatRole)).toEqual([
      "Admin",
      "Household",
      "Household",
    ]);
  });
});

describe("formatByteProgress", () => {
  it("states both sizes in the total's unit, whole from 100", () => {
    expect(formatByteProgress({ done: 284_000_000, total: 471_000_000 })).toBe("284 of 471 MB");
    expect(formatByteProgress({ done: 1_200_000_000, total: 4_700_000_000 })).toBe("1.2 of 4.7 GB");
    expect(formatByteProgress({ done: 0, total: 0 })).toBe("0 of 0 B");
  });
});

describe("formatRate", () => {
  it("states bytes per second in the rate's own unit", () => {
    expect(formatRate(1_200_000)).toBe("1.2 MB/s");
    expect(formatRate(340_000)).toBe("340 KB/s");
    expect(formatRate(0)).toBe("0 B/s");
  });
});

describe("formatTimeLeft", () => {
  it("says the time left in minutes and hours", () => {
    expect(formatTimeLeft(59)).toBe("under a minute left");
    expect(formatTimeLeft(180)).toBe("3 min left");
    expect(formatTimeLeft(7_200)).toBe("2 h left");
    expect(formatTimeLeft(3_900)).toBe("1 h 5 min left");
  });
});

describe("wholeDaysSince", () => {
  it("counts whole days back to a Unix time, never below zero", () => {
    const nowMs = 1_000_000 * 1000;
    expect(wholeDaysSince(1_000_000 - 3 * 86_400 - 5, nowMs)).toBe(3);
    expect(wholeDaysSince(1_000_000 - 86_399, nowMs)).toBe(0);
    expect(wholeDaysSince(1_000_000 + 60, nowMs)).toBe(0);
  });
});

describe("formatUnixDayMonth", () => {
  it("formats a Unix time in seconds as its day", () => {
    const nowMs = Date.parse("2026-11-13T12:00:00");
    expect(formatUnixDayMonth(Date.parse("2026-11-09T12:00:00") / 1000, nowMs)).toBe("9 Nov");
  });
});

describe("formatUnixDayTime", () => {
  const nowMs = Date.parse("2026-11-13T18:00:00");

  it("names a time of today as Today and its clock time", () => {
    expect(formatUnixDayTime(Date.parse("2026-11-13T09:14:00") / 1000, nowMs)).toBe("Today 09:14");
  });

  it("names a time of another day by its day", () => {
    expect(formatUnixDayTime(Date.parse("2026-11-09T21:05:00") / 1000, nowMs)).toBe("9 Nov 21:05");
  });
});

describe("formatUnixWeekdayDay", () => {
  const nowMs = Date.parse("2026-11-13T18:00:00");

  it("leads the day with its weekday", () => {
    expect(formatUnixWeekdayDay(Date.parse("2026-11-02T17:47:00") / 1000, nowMs)).toBe("Mon 2 Nov");
  });

  it("adds the year only to a day more than half a year away", () => {
    expect(formatUnixWeekdayDay(Date.parse("2025-12-31T08:00:00") / 1000, nowMs)).toBe(
      "Wed 31 Dec 2025",
    );
    expect(formatUnixWeekdayDay(Date.parse("2027-01-08T08:00:00") / 1000, nowMs)).toBe("Fri 8 Jan");
  });
});

describe("formatDayHeading", () => {
  it("reads the weekday and the date, with the year only when more than half a year away", () => {
    const now = new Date(2026, 10, 11);
    expect(formatDayHeading(new Date(2026, 10, 13), now)).toBe("Fri 13 Nov");
    expect(formatDayHeading(new Date(2027, 0, 1), now)).toBe("Fri 1 Jan");
    expect(formatDayHeading(new Date(2027, 6, 2), now)).toBe("Fri 2 Jul 2027");
  });
});

describe("formatUnixDayAt", () => {
  const nowMs = Date.parse("2026-11-13T18:00:00");

  it("names a time of today as Today at its clock time", () => {
    expect(formatUnixDayAt(Date.parse("2026-11-13T05:00:00") / 1000, nowMs)).toBe("Today at 05:00");
  });

  it("names a time of another day by its day", () => {
    expect(formatUnixDayAt(Date.parse("2026-11-02T17:47:00") / 1000, nowMs)).toBe("2 Nov at 17:47");
  });
});

describe("formatElapsed", () => {
  it("counts seconds under a minute", () => {
    expect([formatElapsed(0), formatElapsed(59.9)]).toEqual(["0 s", "59 s"]);
  });

  it("counts minutes and their seconds under an hour", () => {
    expect([formatElapsed(88), formatElapsed(360), formatElapsed(3599)]).toEqual([
      "1 min 28 s",
      "6 min",
      "59 min 59 s",
    ]);
  });

  it("counts hours and their minutes from an hour", () => {
    expect([formatElapsed(3600), formatElapsed(7500)]).toEqual(["1 h", "2 h 5 min"]);
  });
});

describe("formatNearTime", () => {
  const nowMs = Date.parse("2026-11-13T18:00:00");

  it("reads a time of today as its clock time", () => {
    expect(formatNearTime("2026-11-13T10:12:00", nowMs)).toBe("10:12");
  });

  it("says tomorrow before a time of the next day", () => {
    expect(formatNearTime("2026-11-14T06:00:00", nowMs)).toBe("tomorrow 06:00");
    expect(formatNearTime("2026-11-14T23:30:00", nowMs)).toBe("tomorrow 23:30");
  });

  it("reads a time of any other day as its day", () => {
    expect(formatNearTime("2026-11-12T23:00:00", nowMs)).toBe("12 Nov");
    expect(formatNearTime("2026-11-20T09:00:00", nowMs)).toBe("20 Nov");
  });
});

describe("isToday", () => {
  const nowMs = Date.parse("2026-11-13T18:00:00");

  it("is true from the day's first second to its last", () => {
    expect(isToday(Date.parse("2026-11-13T00:00:00") / 1000, nowMs)).toBe(true);
    expect(isToday(Date.parse("2026-11-13T23:59:59") / 1000, nowMs)).toBe(true);
  });

  it("is false the day before and the day after", () => {
    expect(isToday(Date.parse("2026-11-12T23:59:59") / 1000, nowMs)).toBe(false);
    expect(isToday(Date.parse("2026-11-14T00:00:00") / 1000, nowMs)).toBe(false);
  });
});

describe("formatClock", () => {
  it("pads the hour and the minute", () => {
    expect(formatClock(Date.parse("2026-11-13T09:05:00") / 1000)).toBe("09:05");
  });
});

describe("formatClockOf", () => {
  it("reads a date's local clock time, padded", () => {
    expect(formatClockOf(new Date(2026, 10, 13, 9, 5, 59))).toBe("09:05");
    expect(formatClockOf(new Date(2026, 10, 13, 23, 0))).toBe("23:00");
  });
});

describe("unixToIso", () => {
  it("gives the instant of a Unix time in seconds", () => {
    expect(unixToIso(1_763_025_240)).toBe("2025-11-13T09:14:00.000Z");
  });
});

describe("formatReleaseAge", () => {
  const NOW_MS = 1_800_000_000_000;
  const ago = (secs: number) => NOW_MS / 1000 - secs;

  it.each([
    [0, "under an hour"],
    [3_599, "under an hour"],
    [3_600, "1 hour"],
    [5 * 3_600, "5 hours"],
    [86_400, "1 day"],
    [3 * 86_400, "3 days"],
    [29 * 86_400, "29 days"],
    [30 * 86_400, "1 month"],
    [210 * 86_400, "7 months"],
    [364 * 86_400, "12 months"],
    [365 * 86_400, "1 year"],
    [800 * 86_400, "2 years"],
  ])("%i seconds ago reads %s", (secs, words) => {
    expect(formatReleaseAge(ago(secs), NOW_MS)).toBe(words);
  });

  it("reads a time still ahead as under an hour", () => {
    expect(formatReleaseAge(ago(-500), NOW_MS)).toBe("under an hour");
  });
});

describe("fileName", () => {
  it("is the last segment of a path, either separator", () => {
    expect(fileName("/library/tv/MobLand/S02E05.mkv")).toBe("S02E05.mkv");
    expect(fileName("D:\\media\\a.flac")).toBe("a.flac");
    expect(fileName("loose.mkv")).toBe("loose.mkv");
  });
});

describe("formatAgo", () => {
  const nowSecs = 1_763_000_000;
  const ago = (secs: number) => formatAgo(nowSecs - secs, nowSecs * 1000);

  it("words an age in minutes, hours, then days, yesterday for one day", () => {
    expect([ago(30), ago(5 * 60), ago(2 * 3600), ago(86_400), ago(16 * 86_400)]).toEqual([
      "Just now",
      "5 min ago",
      "2 h ago",
      "Yesterday",
      "16 days ago",
    ]);
  });

  it("reads a time in the future as just now", () => {
    expect(ago(-600)).toBe("Just now");
  });
});

describe("wholePercent", () => {
  it("rounds a fraction to a whole percent", () => {
    expect(wholePercent(0.624)).toBe(62);
    expect(wholePercent(0.625)).toBe(63);
  });

  it("clamps a fraction outside 0..1", () => {
    expect(wholePercent(-0.2)).toBe(0);
    expect(wholePercent(1.4)).toBe(100);
  });
});
