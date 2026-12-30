import type { ReactNode } from "react";
import { Link } from "react-router";
import { RefreshCw, Tag, type LucideIcon } from "lucide-react";

import { ScanBar } from "@/components/blocks/attention-list";
import { RowTile, SETTINGS_CARD } from "@/components/blocks/settings-row";
import { PHONE_WIDE_ACTION } from "@/components/primitives/row-action";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { hasRun, NAMING_WORDS, namingFigure, scanCounts } from "@/hooks/useLibraryScan";
import type {
  LibraryMediaView,
  MissingSetting,
  NamingView,
  ScanRootView,
  ScanStatusView,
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
import { factChip } from "@/lib/status/chip";
import { isSkipped, skippedWord } from "@/lib/status/scan";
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
        "max-lg:@max-[12rem]:col-span-1 max-lg:@max-[12rem]:border-l-0",
        index > 0 && "max-lg:@max-[12rem]:border-t",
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
    <div className="@container">
      <div className="grid grid-cols-2 lg:auto-cols-fr lg:grid-flow-col lg:grid-cols-none max-lg:@max-[12rem]:grid-cols-1">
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

interface Progress {
  fraction: number;
  figure: string;
}

/**
 * A card's row for a piece of work: its tile and title, the bar with its figure while
 * `progress` is known, and `children` under them.
 */
export function ProgressRow({
  icon,
  title,
  mono = false,
  progress,
  children,
}: {
  icon: LucideIcon;
  title: string;
  mono?: boolean;
  progress: Progress | null;
  children: ReactNode;
}) {
  return (
    <div className="flex min-h-16 items-center gap-3 py-3 pr-7 pl-4">
      <RowTile icon={icon} />
      <div className="@container min-w-0 flex-1">
        <div className="flex items-baseline justify-between gap-3 @max-[14rem]:flex-wrap">
          <span
            className={cn(
              "text-body font-medium",
              mono &&
                "truncate font-mono @max-[14rem]:wrap-anywhere @max-[14rem]:whitespace-normal",
            )}
          >
            {title}
          </span>
          {progress === null ? null : (
            <span className="shrink-0 text-small text-muted-foreground">{progress.figure}</span>
          )}
        </div>
        {progress === null ? null : (
          <ScanBar
            progress={progress.fraction}
            label={`${title}, ${progress.figure}`}
            className="max-w-none"
          />
        )}
        {children}
      </div>
    </div>
  );
}

const ROW_WORD = "mt-1.5 text-small text-muted-foreground";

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
    <ProgressRow
      icon={MEDIA[root.media_type].icon}
      title={root.path}
      mono
      progress={unseen ? null : { fraction, figure }}
    >
      <p className={ROW_WORD}>
        {skipped || walk.phase === "waiting" ? (
          <StatusChip status={factChip(skipped ? "failed" : "missing", word)} variant="line" />
        ) : walk.phase === "scanning" && total !== null && total > 0 ? (
          `${word} · ${wholePercent(fraction)}%`
        ) : (
          word
        )}
      </p>
    </ProgressRow>
  );
}

function NamingProgress({ naming }: { naming: NamingView }) {
  const figure = namingFigure(naming);
  const progress = figure === null ? null : { fraction: naming.done / naming.total, figure };
  return (
    <ProgressRow icon={Tag} title={NAMING_WORDS} progress={progress}>
      {progress === null ? null : <p className={ROW_WORD}>{wholePercent(progress.fraction)}%</p>}
    </ProgressRow>
  );
}

/** The turning ring of a card whose work goes on. */
export function Spinner({ className }: { className: string }) {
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

const MISSING_SETTING = cn(PHONE_WIDE_ACTION, "lg:h-8 lg:min-h-0 lg:w-auto lg:text-small");

function MissingSettings({
  view,
  onMissingSetting,
}: {
  view: ScanStatusView;
  onMissingSetting: (() => void) | undefined;
}) {
  const settings = missingSettings(view);
  return settings.length === 0 ? null : (
    <div className="flex flex-col gap-2 px-4 py-3 lg:flex-row">
      {settings.map((setting) => {
        const { action } = SETTING_NAMES[setting];
        return onMissingSetting === undefined ? (
          <Button key={setting} asChild variant="outline" className={MISSING_SETTING}>
            <Link to={SETTING_ROUTE}>{action}</Link>
          </Button>
        ) : (
          <Button
            key={setting}
            type="button"
            variant="outline"
            className={MISSING_SETTING}
            onClick={onMissingSetting}
          >
            {action}
          </Button>
        );
      })}
    </div>
  );
}

/**
 * A running scan: since when and for how long, a button per setting it waits
 * for, each root folder's walk with its bar, how far the writing of names into
 * the songs has got while it runs, and the counts so far. The buttons run
 * `onMissingSetting`, else lead to the settings.
 */
export function ScanRunning({
  view,
  nowMs,
  onMissingSetting,
}: {
  view: ScanStatusView;
  nowMs: number;
  onMissingSetting?: (() => void) | undefined;
}) {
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
      <MissingSettings view={view} onMissingSetting={onMissingSetting} />
      {view.roots.map((root) => (
        <RootProgress key={root.path} root={root} />
      ))}
      {view.naming === null ? null : <NamingProgress naming={view.naming} />}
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
  disabled = false,
}: {
  view: ScanStatusView | undefined;
  variant: "default" | "outline";
  className?: string;
  onStart: () => void;
  pending: boolean;
  disabled?: boolean;
}) {
  const again = view !== undefined && hasRun(view);
  return (
    <Button
      type="button"
      variant={variant}
      className={className}
      onClick={onStart}
      disabled={view?.state === "running" || pending || disabled}
    >
      {again ? <RefreshCw aria-hidden /> : null}
      {again ? "Scan again" : "Scan my library"}
    </Button>
  );
}
