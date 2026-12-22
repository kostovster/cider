import { Link } from "react-router";
import { toast } from "sonner";
import { RefreshCw } from "lucide-react";

import { ScanBar } from "@/components/blocks/attention-list";
import { RowTile, SETTINGS_CARD } from "@/components/blocks/settings-row";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import {
  hasRun,
  isAlreadyRunning,
  scanCounts,
  useScanStatus,
  useStartScan,
} from "@/hooks/useLibraryScan";
import {
  errorMessage,
  type LibraryMediaView,
  type MissingSetting,
  type ScanRootView,
  type ScanStatusView,
} from "@/lib/api";
import { SETTING_NAMES, SETTING_ROUTE } from "@/lib/attention";
import {
  formatClock,
  formatCount,
  formatElapsed,
  MS_PER_SECOND,
  SECS_PER_MINUTE,
  wholePercent,
} from "@/lib/format";
import { MEDIA } from "@/lib/libraryMedia";
import { SCAN_REVIEW_PATH } from "@/lib/scanReview";
import { factChip, isSkipped, skippedFolders, skippedWord } from "@/lib/status";
import { cn, unreachable } from "@/lib/utils";

const SOURCES = {
  movies: "TMDB",
  tv: "TMDB",
  music: "MusicBrainz",
} as const satisfies Record<LibraryMediaView, string>;

function Cell({
  value,
  label,
  index,
  count,
}: {
  value: string;
  label: string;
  index: number;
  count: number;
}) {
  return (
    <div
      className={cn(
        "px-4 py-3 lg:p-4",
        index > 0 && "lg:border-l lg:border-border",
        index % 2 === 1 && "max-lg:border-l max-lg:border-border",
        index >= 2 && "max-lg:border-t max-lg:border-border",
        index === count - 1 && count % 2 === 1 && "max-lg:col-span-2 max-lg:border-l-0",
      )}
    >
      <p className="text-section tracking-normal">{value}</p>
      <p className="text-small text-muted-foreground lg:text-body lg:font-medium lg:text-foreground">
        {label}
      </p>
    </div>
  );
}

function ScanOutcome({ view }: { view: ScanStatusView }) {
  const counts = scanCounts(view);
  return counts.length === 0 ? null : (
    <div className="grid grid-cols-2 lg:auto-cols-fr lg:grid-flow-col lg:grid-cols-none">
      {counts.map(({ label, count }, index) => (
        <Cell
          key={label}
          value={formatCount(count)}
          label={label}
          index={index}
          count={counts.length}
        />
      ))}
    </div>
  );
}

function walkWord({ walk, done, media_type }: ScanRootView): string {
  if (isSkipped(walk)) {
    return skippedWord(walk.phase, done);
  }
  switch (walk.phase) {
    case "waiting":
      return walk.waiting_for === null
        ? `Waiting for ${SOURCES[media_type]} to answer`
        : `Waiting for ${SETTING_NAMES[walk.waiting_for].phrase}`;
    case "queued":
      return "Queued";
    case "scanning":
      return "Scanning";
    case "finished":
      return "Done";
    default:
      return unreachable(walk, `unknown root walk: ${JSON.stringify(walk)}`);
  }
}

function RootProgress({ root }: { root: ScanRootView }) {
  const { total, done, walk } = root;
  const fraction = total === null || total === 0 ? 0 : done / total;
  const figure =
    total === null
      ? `${formatCount(done)} so far`
      : `${formatCount(done)} of ${formatCount(total)}`;
  const word = walkWord(root);
  const skipped = isSkipped(walk);
  const unseen = skipped && done === 0;
  return (
    <div className="flex min-h-16 items-center gap-3 py-3 pr-7 pl-4">
      <RowTile icon={MEDIA[root.media_type].icon} />
      <div className="min-w-0 flex-1">
        <div className="flex items-baseline justify-between gap-3">
          <span className="truncate font-mono text-body font-medium">{root.path}</span>
          {unseen ? null : (
            <span className="shrink-0 text-small text-muted-foreground">{figure}</span>
          )}
        </div>
        {unseen ? null : (
          <ScanBar progress={fraction} label={`${root.path}, ${figure}`} className="max-w-none" />
        )}
        <p className="mt-1.5 text-small text-muted-foreground">
          {skipped || walk.phase === "waiting" ? (
            <StatusChip status={factChip(skipped ? "failed" : "missing", word)} variant="line" />
          ) : walk.phase === "scanning" && total !== null && total > 0 ? (
            `${word} · ${wholePercent(fraction)}%`
          ) : (
            word
          )}
        </p>
      </div>
    </div>
  );
}

function Spinner({ className }: { className: string }) {
  return (
    <span
      aria-hidden
      className={cn(
        "shrink-0 animate-spin rounded-full border-2 border-input border-t-foreground will-change-transform contain-layout contain-paint motion-reduce:animate-none",
        className,
      )}
    />
  );
}

function missingSettings(view: ScanStatusView): MissingSetting[] {
  const settings = view.roots.flatMap((root) =>
    root.walk.phase === "waiting" && root.walk.waiting_for !== null ? [root.walk.waiting_for] : [],
  );
  return [...new Set(settings)];
}

function MissingSettings({ view }: { view: ScanStatusView }) {
  const settings = missingSettings(view);
  return settings.length === 0 ? null : (
    <div className="flex flex-col gap-2 px-4 py-3 lg:flex-row">
      {settings.map((setting) => (
        <Button
          key={setting}
          asChild
          variant="outline"
          className="h-11 w-full text-body-m font-medium lg:h-8 lg:w-auto lg:text-small"
        >
          <Link to={SETTING_ROUTE}>{SETTING_NAMES[setting].action}</Link>
        </Button>
      ))}
    </div>
  );
}

/**
 * A running scan: since when and for how long, a button per setting it waits
 * for, each root folder's walk with its bar, and the counts so far.
 */
export function ScanRunning({ view, nowMs }: { view: ScanStatusView; nowMs: number }) {
  const started = view.started_at ?? Math.floor(nowMs / MS_PER_SECOND);
  const elapsed = Math.max(0, Math.floor(nowMs / MS_PER_SECOND) - started);
  const soFar = elapsed < SECS_PER_MINUTE ? elapsed : elapsed - (elapsed % SECS_PER_MINUTE);
  return (
    <div className={SETTINGS_CARD}>
      <div className="flex min-h-14 items-center gap-3 px-4 py-2.5 lg:min-h-16 lg:py-3">
        <span
          aria-hidden
          className="grid size-9 shrink-0 place-items-center rounded-md bg-secondary max-lg:hidden"
        >
          <Spinner className="size-5" />
        </span>
        <div className="min-w-0 flex-1">
          <p className="flex items-center gap-2 text-body font-medium">
            <Spinner className="size-4 lg:hidden" />
            Scanning since {formatClock(started)}
          </p>
          <p className="text-small text-muted-foreground">
            {formatElapsed(soFar)} so far · you can review while it runs
          </p>
        </div>
      </div>
      <MissingSettings view={view} />
      {view.roots.map((root) => (
        <RootProgress key={root.path} root={root} />
      ))}
      <ScanOutcome view={view} />
    </div>
  );
}

/** The scan start control: Scan my library, or Scan again once a scan has run. */
export function StartScanButton({
  view,
  variant,
  className,
  onStart,
  pending,
}: {
  view: ScanStatusView | undefined;
  variant: "default" | "outline";
  className?: string;
  onStart: () => void;
  pending: boolean;
}) {
  const again = view !== undefined && hasRun(view);
  return (
    <Button
      type="button"
      variant={variant}
      className={className}
      onClick={onStart}
      disabled={view?.state === "running" || pending}
    >
      {again ? <RefreshCw aria-hidden /> : null}
      {again ? "Scan again" : "Scan my library"}
    </Button>
  );
}

function ScanWaiting({ waitingOn, checks }: { waitingOn: string | null; checks: number }) {
  return (
    <div className="flex flex-col gap-1 text-sm text-status-upcoming">
      <p className="font-medium">The scan is waiting</p>
      <p className="first-letter:uppercase">{waitingOn ?? "A metadata provider did not answer."}</p>
      <p className="text-muted-foreground">
        Still waiting after {checks} {checks === 1 ? "check" : "checks"}.
      </p>
    </div>
  );
}

function ScanSummary({ view }: { view: ScanStatusView }) {
  const counts = [
    { label: "Adopted", value: view.confident },
    { label: "Uncertain", value: view.needs_review },
    { label: "No match", value: view.no_match },
  ];
  return (
    <div className="flex flex-col gap-3">
      <div className="grid grid-cols-3 overflow-hidden rounded-md border border-border bg-card">
        {counts.map((count, index) => (
          <div key={count.label} className={cn("px-4 py-3", index > 0 && "border-l border-border")}>
            <p className="text-small text-muted-foreground">{count.label}</p>
            <p className="text-section tracking-normal">{formatCount(count.value)}</p>
          </div>
        ))}
      </div>
      <Button asChild variant="outline" className="self-start">
        <Link to={SCAN_REVIEW_PATH}>Review matches</Link>
      </Button>
    </div>
  );
}

/**
 * The library scan as the first-run wizard's step shows it: the last run's counts or
 * what a running scan waits on, then the start control.
 */
export function ScanPanel({ startVariant = "default" }: { startVariant?: "default" | "outline" }) {
  const status = useScanStatus();
  const { start, alreadyRunning } = useStartScan();
  const view = status.data;
  const running = view?.state === "running";
  const completed = view?.state === "completed";
  const failed = view?.state === "failed";
  const skipped = view === undefined ? null : skippedFolders(view);
  const startLabel = failed ? "Try again" : completed ? "Scan again" : "Scan my library";
  const handleStartScan = () =>
    start.mutate(undefined, {
      onError: (err) => {
        if (!isAlreadyRunning(err)) {
          toast.error(errorMessage(err, "Couldn't start the scan."));
        }
      },
    });

  return (
    <div data-testid="scan-panel" className="flex flex-col gap-4">
      {completed && view ? <ScanSummary view={view} /> : null}
      <div className="flex flex-col gap-3">
        {failed && view ? (
          <p className="text-sm text-destructive">Scan failed: {view.error ?? "unknown error"}</p>
        ) : null}
        {skipped === null ? null : <p className="text-sm text-status-failed">{skipped}</p>}
        {status.isError ? (
          <p className="text-sm text-destructive">
            Couldn't load the scan status.{" "}
            <button
              type="button"
              className="underline"
              // refetch never rejects; a failure lands in status.isError again.
              onClick={() => void status.refetch()}
            >
              Retry
            </button>
          </p>
        ) : null}
        <Button
          type="button"
          variant={startVariant}
          className="self-start"
          onClick={handleStartScan}
          disabled={running || start.isPending}
        >
          {startLabel}
        </Button>
        {running && view ? (
          <p className="text-sm text-muted-foreground">
            Found {view.total_seen} items, {view.needs_review} uncertain.
          </p>
        ) : null}
        {running && view && 0 < view.deferred ? (
          <ScanWaiting waitingOn={view.waiting_on ?? null} checks={view.deferred} />
        ) : null}
        {alreadyRunning && running ? (
          <p className="text-sm text-muted-foreground">A scan is already running.</p>
        ) : null}
      </div>
    </div>
  );
}
