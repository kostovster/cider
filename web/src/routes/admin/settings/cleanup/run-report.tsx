import { useState } from "react";

import type { ManualCleanupRun } from "@/lib/api";
import { formatUnixDayAt, lowerFirst } from "@/lib/format";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import { shownRun, type Runs } from "@/routes/admin/settings/cleanup/cleanup-queries";
import type { RunReport } from "@/routes/admin/settings/cleanup/useRunReport";

const RUN_WORDS = {
  report: {
    running: "A report is running",
    next: "It shows under Last run once it is done.",
    ended: "The report has ended. It shows under Last run.",
  },
  execute: {
    running: "A cleanup is running",
    next: "Its report shows under Last run once it is done.",
    ended: "The cleanup has ended. Its report shows under Last run.",
  },
} as const;

export function RunReportButton({ report, className }: { report: RunReport; className: string }) {
  return (
    <Button
      type="button"
      variant="outline"
      className={className}
      disabled={report.isBusy}
      onClick={report.start}
    >
      {report.isBusy ? "Running…" : "Run report now"}
    </Button>
  );
}

export function RunRefusal({ report }: { report: RunReport }) {
  return report.refusal === null ? null : (
    <RowError error={report.refusal} fallback="The report could not run." />
  );
}

type RunningCleanup = Extract<ManualCleanupRun, { state: "running" }>;

/** What a run started by hand is doing, for the place Last run stands in. */
export function RunStanding({ report, runs }: { report: RunReport; runs: Runs }) {
  const { data: run, isError, error } = report.run;
  const nowMs = Date.now();
  // The run this page last saw going: its end is told to a screen reader once it is recorded.
  const [followed, setFollowed] = useState<RunningCleanup | null>(null);
  if (run?.state === "running" && run !== followed) {
    setFollowed(run);
  }
  const latest = shownRun(runs);
  const hasEnded =
    run?.state === "idle" &&
    followed !== null &&
    latest !== undefined &&
    followed.since <= latest.ran_at;
  return (
    <div>
      <div role="status">
        {run?.state === "running" ? (
          <p className="mt-1 text-small text-muted-foreground">
            {`${RUN_WORDS[run.mode].running}, started ${lowerFirst(formatUnixDayAt(run.since, nowMs))}. ${RUN_WORDS[run.mode].next}`}
          </p>
        ) : null}
        {hasEnded ? <p className="sr-only">{RUN_WORDS[followed.mode].ended}</p> : null}
      </div>
      {run?.state === "unsaved" ? (
        <p role="alert" className="mt-1 text-small text-status-failed">
          {`${formatUnixDayAt(run.ended_at, nowMs)} · ${run.message}`}
        </p>
      ) : null}
      {isError ? (
        <RowError error={error} fallback="Couldn't check whether a report is running." />
      ) : null}
    </div>
  );
}
