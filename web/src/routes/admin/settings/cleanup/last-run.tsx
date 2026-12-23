import { useState, type ReactNode } from "react";
import { ChevronRight } from "lucide-react";

import type { CleanupRunView } from "@/lib/api";
import {
  formatBytes,
  formatCount,
  formatUnixDayAt,
  formatUnixDayTime,
  lowerFirst,
} from "@/lib/format";
import { episodeCode } from "@/lib/seriesMeta";
import { cn } from "@/lib/utils";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { shownRun, type Runs } from "@/routes/admin/settings/cleanup/cleanup-queries";
import { runOutcome, runsHistory } from "@/routes/admin/settings/cleanup/cleanup-words";

// The full report lists at most this many items; the rest are counted.
const REPORT_CAP = 50;

function Report({ run }: { run: CleanupRunView }) {
  const { report } = run;
  const items = [
    ...report.movies.map((movie) => ({
      key: `m-${movie.movie_id}`,
      text: `${movie.title} · ${formatBytes(movie.bytes)}`,
    })),
    ...report.episodes.map((episode) => ({
      key: `e-${episode.series_id}-${episode.season}-${episode.episode}`,
      text: `${episode.series_title} ${episodeCode(episode.season, episode.episode)}${
        episode.file_deleted ? "" : " (file kept, shared)"
      }`,
    })),
  ];
  const hidden = items.length - REPORT_CAP;
  return items.length === 0 ? (
    <p className="text-small text-muted-foreground">Nothing was eligible.</p>
  ) : (
    <div>
      <ul className="flex flex-col gap-1 text-small text-muted-foreground">
        {items.slice(0, REPORT_CAP).map((item) => (
          <li key={item.key}>{item.text}</li>
        ))}
      </ul>
      {hidden > 0 ? (
        <p className="mt-1 text-small text-muted-foreground">and {formatCount(hidden)} more</p>
      ) : null}
    </div>
  );
}

function WithLatestRun({
  runs,
  children,
}: {
  runs: Runs;
  children: (list: CleanupRunView[], latest: CleanupRunView) => ReactNode;
}) {
  if (runs.isError) {
    return <RowError error={runs.error} fallback="Couldn't load the last run." />;
  }
  const list = runs.data;
  if (list === undefined) {
    return <Skeleton aria-hidden className="h-10 w-full" />;
  }
  const latest = shownRun(runs);
  if (latest === undefined) {
    return <p className="text-body-m text-muted-foreground lg:text-body">No run yet.</p>;
  }
  return children(list, latest);
}

function LastRunLines({ list, latest }: { list: CleanupRunView[]; latest: CleanupRunView }) {
  const nowMs = Date.now();
  const history = runsHistory(list, nowMs);
  const failed = Boolean(latest.report.reason);
  return (
    <div className="min-w-0 flex-1 text-left">
      <p className={cn("text-body-m", failed && "text-status-failed")}>
        {formatUnixDayAt(latest.ran_at, nowMs)} · {lowerFirst(runOutcome(latest))}
      </p>
      {history === null ? null : <p className="text-small text-muted-foreground">{history}</p>}
    </div>
  );
}

export function PhoneLastRun({ runs }: { runs: Runs }) {
  const [open, setOpen] = useState(false);
  return (
    <WithLatestRun runs={runs}>
      {(list, latest) => (
        <div className="flex flex-col gap-3">
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
            className="flex min-h-14 w-full items-center gap-3 outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <LastRunLines list={list} latest={latest} />
            <ChevronRight
              aria-hidden
              className={cn("size-5 shrink-0 text-muted-foreground", open && "rotate-90")}
            />
          </button>
          {open ? <Report run={latest} /> : null}
        </div>
      )}
    </WithLatestRun>
  );
}

export function SummaryLastRun({ runs }: { runs: Runs }) {
  const [open, setOpen] = useState(false);
  return (
    <WithLatestRun runs={runs}>
      {(_list, run) => (
        <div className="flex flex-col gap-3">
          <p
            className={cn(
              "flex flex-wrap items-center gap-x-5 text-body",
              run.report.reason && "text-status-failed",
            )}
          >
            <span>
              {formatUnixDayTime(run.ran_at)} · {lowerFirst(runOutcome(run))}
            </span>
            <Button
              type="button"
              variant="link"
              aria-expanded={open}
              className="h-auto px-0 py-0 text-body"
              onClick={() => setOpen(!open)}
            >
              {open ? "Hide report" : "View report"}
            </Button>
          </p>
          {open ? <Report run={run} /> : null}
        </div>
      )}
    </WithLatestRun>
  );
}
