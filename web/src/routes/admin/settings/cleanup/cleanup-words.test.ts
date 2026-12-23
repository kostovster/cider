import { describe, expect, it } from "vitest";

import type { CleanupReport, CleanupRunView, CleanupSettingsView } from "@/lib/api";
import {
  cadenceLead,
  cadenceWord,
  countsSummary,
  lastRunFinding,
  phoneLine,
  quorumOf,
  runOutcome,
  runsHistory,
  runsSummary,
} from "@/routes/admin/settings/cleanup/cleanup-words";
import { makeCleanupPolicy } from "@/test/library";

const NOW = new Date(2026, 10, 13, 18, 0).getTime();
const GB = 1_000_000_000;

// Daily at 05:00, 48 hours, 3 of owner, kim, Robin, alex and jo (accounts 1 to 5), at least half.
const DAILY = makeCleanupPolicy();
const SUNDAYS: CleanupSettingsView = { ...DAILY, cadence: "weekly", weekday: 6 };
const MONDAYS: CleanupSettingsView = { ...DAILY, cadence: "weekly", weekday: 0 };
const SOME_DAY: CleanupSettingsView = { ...DAILY, cadence: "weekly", weekday: null };
const NOBODY: CleanupSettingsView = { ...DAILY, watch_accounts: [], watch_quorum: 1 };
const OWNER_ALONE: CleanupSettingsView = {
  ...DAILY,
  watch_accounts: [{ id: 1, name: "owner" }],
  watch_quorum: 1,
};

function report(movies: number, episodes: number, reason: string | null = null): CleanupReport {
  return {
    movies: Array.from({ length: movies }, (_, i) => ({
      movie_id: i,
      title: "Movie",
      bytes: GB,
    })),
    episodes: Array.from({ length: episodes }, (_, i) => ({
      series_id: 1,
      series_title: "Show",
      season: 1,
      episode: i,
      bytes: 2 * GB,
      file_deleted: true,
    })),
    accounts: [],
    skipped: 0,
    reason,
  };
}

function run(mode: "report" | "execute", body: CleanupReport, daysAgo = 0): CleanupRunView {
  const ranAt = new Date(2026, 10, 13 - daysAgo, 5, 0).getTime() / 1000;
  return { id: 1, mode, ran_at: ranAt, report: body };
}

const STOPPED = report(0, 0, "Plex took too long to answer.");

describe("the schedule in words", () => {
  it.each([
    ["daily", DAILY, "Daily at", "every day"],
    ["weekly on its last day", SUNDAYS, "Every Sunday at", "every week"],
    ["weekly on its first day", MONDAYS, "Every Monday at", "every week"],
    ["weekly with no day stored", SOME_DAY, "Weekly at", "every week"],
  ])("names a %s one", (_name, settings, lead, word) => {
    expect([cadenceLead(settings), cadenceWord(settings)]).toEqual([lead, word]);
  });
});

describe("the policy in one line each", () => {
  it.each([
    [
      "five accounts",
      DAILY,
      "Daily at 05:00 · 48 h after the last watch",
      "3 of alex, jo, kim, owner and Robin must have watched",
      "Daily 05:00 · 3 of 5 accounts",
    ],
    [
      "one account",
      OWNER_ALONE,
      "Daily at 05:00 · 48 h after the last watch",
      "1 of owner must have watched",
      "Daily 05:00 · 1 of 1 account",
    ],
    [
      "no account",
      NOBODY,
      "Daily at 05:00 · 48 h after the last watch",
      "No account counts yet",
      "Daily 05:00",
    ],
    [
      "a weekly run",
      SUNDAYS,
      "Every Sunday at 05:00 · 48 h after the last watch",
      "3 of alex, jo, kim, owner and Robin must have watched",
      "Every Sunday 05:00 · 3 of 5 accounts",
    ],
  ])("sums up %s", (_name, settings, runs, counts, phone) => {
    expect([runsSummary(settings), countsSummary(settings), phoneLine(settings)]).toEqual([
      runs,
      counts,
      phone,
    ]);
  });
});

describe("a run in words", () => {
  it.each([
    [
      "a report that found nothing",
      run("report", report(0, 0)),
      "Found nothing to delete",
      "The last run found nothing to delete.",
    ],
    [
      "a report that found one item",
      run("report", report(1, 0)),
      "Would delete 1 item · 1.0 GB",
      "The last run would have deleted 1 item.",
    ],
    [
      "a cleanup that deleted nothing",
      run("execute", report(0, 0)),
      "Deleted nothing",
      "The last run found nothing to delete.",
    ],
    [
      "a cleanup that deleted movies and episodes",
      run("execute", report(1, 2)),
      "Deleted 3 items · 5.0 GB",
      "The last run deleted 3 items.",
    ],
    [
      "a stopped run",
      run("execute", STOPPED),
      "Stopped: Plex took too long to answer.",
      "The last run stopped before it planned anything.",
    ],
  ])("tells %s", (_name, latest, outcome, finding) => {
    expect([runOutcome(latest), lastRunFinding([latest])]).toEqual([outcome, finding]);
  });

  it("finds nothing to say about a last run when none happened", () => {
    expect(lastRunFinding([])).toBe("No run has happened yet.");
  });

  it("speaks of the newest run alone", () => {
    expect(lastRunFinding([run("report", report(0, 0)), run("execute", report(4, 0), 1)])).toBe(
      "The last run found nothing to delete.",
    );
  });
});

describe("what the runs deleted over time", () => {
  it.each([
    ["no run", [], null],
    [
      "a first run today that deleted nothing",
      [run("execute", report(0, 0))],
      "Nothing deleted in the last 1 day",
    ],
    [
      "runs that deleted nothing",
      [run("execute", report(0, 0)), run("execute", STOPPED, 4)],
      "Nothing deleted in the last 5 days",
    ],
    [
      "a report that found something",
      [run("report", report(2, 0), 1)],
      "Nothing deleted in the last 2 days",
    ],
    [
      "the newest run that deleted",
      [
        run("execute", report(0, 0)),
        run("execute", report(1, 0), 1),
        run("execute", report(9, 0), 3),
      ],
      "Last deleted something 12 Nov at 05:00",
    ],
  ])("tells %s", (_name, runs, history) => {
    expect(runsHistory(runs, NOW)).toBe(history);
  });
});

describe("the server's bar, known for what is saved alone", () => {
  it.each([
    ["the saved accounts and rule", ["1", "2", "3", "4", "5"], "half", 3],
    ["the saved accounts ticked in another order", ["5", "3", "1", "2", "4"], "half", 3],
    ["one account less", ["1", "2", "3", "4"], "half", null],
    ["another account in place of a saved one", ["1", "2", "3", "4", "6"], "half", null],
    ["another rule", ["1", "2", "3", "4", "5"], "any_two", null],
  ] as const)("answers for %s", (_name, ticked, rule, quorum) => {
    expect(quorumOf(DAILY, ticked, rule)).toBe(quorum);
  });
});
