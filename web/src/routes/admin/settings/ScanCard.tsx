import type { ReactNode } from "react";
import { Link, Navigate } from "react-router";
import { FolderSearch } from "lucide-react";

import { ScanRunning, StartScanButton } from "@/components/blocks/scan-panel";
import {
  hasRun,
  scanCounts,
  useScanStatus,
  useStartScan,
  type StartScan,
} from "@/hooks/useLibraryScan";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { PageHeader } from "@/components/primitives/page-header";
import { DESKTOP_ROW_ACTION, PHONE_WIDE_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useHome } from "@/hooks/useHome";
import { useLayout, type Layout } from "@/hooks/useLayout";
import type { HomeView, ScanStatusView } from "@/lib/api";
import {
  formatClock,
  formatCount,
  formatCountOf,
  formatElapsed,
  formatList,
  formatUnixDayMonth,
  formatUnixWeekdayDay,
} from "@/lib/format";
import { SCAN_REVIEW_PATH } from "@/lib/pages";
import { settingsHref, settingsSection } from "@/lib/settingsSections";
import { scanChip, skippedFolders } from "@/lib/status/scan";
import { useTidyUp } from "@/routes/admin/settings/tidy/useTidyUp";
import { useSongNames } from "@/routes/admin/settings/useSongNames";

const LIBRARY_PATH = settingsSection("library").path;
const SCAN_PAGE = `${LIBRARY_PATH}/scan`;

type Pending = NonNullable<HomeView["attention"]["review_pending"]>;

// The review row names this many folders, then counts the rest.
const NAMED_FOLDERS = 3;

function countsLine(view: ScanStatusView): string {
  const counts = scanCounts(view).map(
    ({ label, count }) => `${formatCount(count)} ${label.toLowerCase()}`,
  );
  const tidied = view.tidied_albums > 0 ? [`${formatCount(view.tidied_albums)} tidied up`] : [];
  const named =
    view.named_songs > 0
      ? [formatCountOf(view.named_songs, { one: "song named", many: "songs named" })]
      : [];
  const took =
    view.started_at != null && view.finished_at != null
      ? [`took ${formatElapsed(view.finished_at - view.started_at)}`]
      : [];
  return [...counts, ...tidied, ...named, ...took].join(" · ");
}

function lastScanTitle(view: ScanStatusView, layout: Layout): string {
  const started = view.started_at;
  if (started == null) {
    return "No scan has run yet";
  }
  return layout === "phone"
    ? `Last scan ${formatUnixDayMonth(started)}`
    : `Last scan ${formatUnixWeekdayDay(started)}, ${formatClock(started)}`;
}

function waitingNames(pending: Pending): string {
  const named = pending.labels.slice(0, NAMED_FOLDERS);
  const rest = pending.count - named.length;
  return rest > 0 ? `${named.join(", ")} and ${formatCount(rest)} more` : formatList(named);
}

function LastScanRow({ view }: { view: ScanStatusView }) {
  const layout = useLayout();
  const ran = view.started_at != null;
  const reason =
    view.state === "failed"
      ? `The scan failed: ${view.error ?? "no reason given"}`
      : skippedFolders(view);
  return (
    <SettingsRow
      leading={<RowTile icon={FolderSearch} />}
      title={lastScanTitle(view, layout)}
      {...(ran ? { chip: scanChip(view) } : {})}
      detail={countsLine(view)}
      wrapDetail={layout === "phone"}
      reason={reason}
    />
  );
}

interface ReviewProps {
  pending: Pending;
  variant?: "default" | "outline";
}

function ReviewRow({ pending, variant = "default" }: ReviewProps) {
  const layout = useLayout();
  const title = `${formatCountOf(pending.count, { one: "folder waits", many: "folders wait" })} for review`;
  return (
    <SettingsRow
      leading={<RowTile icon={FolderSearch} />}
      title={title}
      detail={waitingNames(pending)}
      {...(layout === "desktop"
        ? {
            actions: (
              <Button asChild variant={variant} className={DESKTOP_ROW_ACTION}>
                <Link to={SCAN_REVIEW_PATH}>{`Review ${formatCount(pending.count)}`}</Link>
              </Button>
            ),
          }
        : {})}
    />
  );
}

function ReviewButton({ pending, variant = "default" }: ReviewProps) {
  return (
    <div className="px-4 py-3">
      <Button asChild variant={variant} className={PHONE_WIDE_ACTION}>
        <Link to={SCAN_REVIEW_PATH}>
          {`Review ${formatCountOf(pending.count, { one: "folder", many: "folders" })}`}
        </Link>
      </Button>
    </div>
  );
}

function usePending(): Pending | null {
  const pending = useHome().data?.attention.review_pending ?? null;
  return pending !== null && pending.count > 0 ? pending : null;
}

/**
 * The library scan as it stands: a running one with its folders, else the last run and the
 * review waiting, with `startButton` below them. Before the first scan that button is all,
 * but for the `settingRows`, which end the last run's card and have one of their own under a
 * running scan.
 */
export function ScanBody({
  scan,
  settingRows = null,
  startButton = null,
  reviewVariant = "default",
  onMissingSetting,
}: {
  scan: StartScan;
  settingRows?: ReactNode;
  startButton?: ReactNode;
  reviewVariant?: "default" | "outline";
  /** Runs for a setting the scan waits for, in place of the link to the settings. */
  onMissingSetting?: () => void;
}) {
  const layout = useLayout();
  const status = useScanStatus();
  const pending = usePending();
  const { start, failed } = scan;
  const view = status.data;

  if (view === undefined) {
    return status.isError ? (
      <RowError error={status.error} fallback="Couldn't load the scan status." />
    ) : (
      <Skeleton aria-hidden className="h-32 w-full rounded-lg" />
    );
  }
  if (view.state === "running") {
    return (
      <div className="flex flex-col gap-4">
        <ScanRunning view={view} nowMs={Date.now()} onMissingSetting={onMissingSetting} />
        {settingRows === null ? null : <div className={SETTINGS_CARD}>{settingRows}</div>}
      </div>
    );
  }
  const startError = failed ? (
    <RowError error={start.error} fallback="Couldn't start the scan." />
  ) : null;
  const nothingYet = startButton !== null && !hasRun(view) && pending === null;

  return (
    <div className="flex flex-col gap-4">
      {startButton === null ? startError : null}
      {nothingYet && settingRows === null ? null : (
        <div className={SETTINGS_CARD}>
          {nothingYet ? null : <LastScanRow view={view} />}
          {pending === null ? null : <ReviewRow pending={pending} variant={reviewVariant} />}
          {pending !== null && layout === "phone" ? (
            <ReviewButton pending={pending} variant={reviewVariant} />
          ) : null}
          {settingRows}
        </div>
      )}
      {startButton === null ? null : (
        <>
          {startButton}
          {startError}
        </>
      )}
    </div>
  );
}

/** What a library scan does, said before it runs. */
export const SCAN_CAPTION =
  "Adds what is already in your folders. Where it finds two copies of the same track, movie or episode, it keeps the better one and deletes the other for good.";

/**
 * Settings › Library's Library scan group from `lg`: the last run, the review waiting and the
 * switches for the music folders and the names in the songs.
 */
export function ScanCard() {
  const status = useScanStatus();
  const scan = useStartScan();
  const tidyUp = useTidyUp(scan);
  const songNames = useSongNames(scan);
  const view = status.data;
  const running = view?.state === "running";
  return (
    <SettingsGroup
      anchor="library-scan"
      title="Library scan"
      drawn
      {...(running ? {} : { description: SCAN_CAPTION })}
      {...(view === undefined || running
        ? {}
        : {
            actions: (
              <StartScanButton
                view={view}
                variant="outline"
                className={DESKTOP_ROW_ACTION}
                onStart={() => scan.start.mutate()}
                pending={scan.start.isPending}
              />
            ),
          })}
    >
      <ScanBody
        scan={scan}
        settingRows={
          <>
            {tidyUp.row}
            {songNames.row}
          </>
        }
      />
      {tidyUp.dialog}
      {songNames.dialog}
    </SettingsGroup>
  );
}

function phoneScanLine(view: ScanStatusView | undefined): ReactNode {
  if (view === undefined) {
    return "Adds what is already on disk";
  }
  if (view.started_at == null) {
    return "No scan yet";
  }
  if (view.state === "running") {
    return <StatusChip status={scanChip(view)} variant="inline" />;
  }
  return (
    <>
      <StatusChip status={scanChip(view)} variant="inline" />
      {view.needs_review > 0 ? ` · ${formatCount(view.needs_review)} to review` : null}
    </>
  );
}

/** Settings › Library's Library scan below `lg`: one row pushing the scan's page, and Review. */
export function ScanSummary() {
  const status = useScanStatus();
  const pending = usePending();
  const view = status.data;
  return (
    <SettingsGroup anchor="library-scan" title="Library scan" drawn>
      <div className={SETTINGS_CARD}>
        <SettingsRow
          leading={<RowTile icon={FolderSearch} />}
          title={
            view === undefined || view.state === "running"
              ? "Library scan"
              : lastScanTitle(view, "phone")
          }
          detail={phoneScanLine(view)}
          to={SCAN_PAGE}
        />
        {pending === null ? null : <ReviewButton pending={pending} />}
      </div>
    </SettingsGroup>
  );
}

/** The phone's Library scan page, pushed from Settings › Library; from `lg` the group is on Library. */
export function LibraryScanPage() {
  return useLayout() === "desktop" ? (
    <Navigate to={settingsHref("library", "library-scan")} replace />
  ) : (
    <PhoneScanPage />
  );
}

function PhoneScanPage() {
  const status = useScanStatus();
  const scan = useStartScan();
  const tidyUp = useTidyUp(scan);
  const songNames = useSongNames(scan);
  return (
    <div className="flex flex-col gap-4">
      <PageHeader title="Library scan" back={{ label: "Library", to: LIBRARY_PATH }} />
      <p className="-mt-2 text-small text-muted-foreground">{SCAN_CAPTION}</p>
      <ScanBody
        scan={scan}
        settingRows={
          <>
            {tidyUp.row}
            {songNames.row}
          </>
        }
        startButton={
          <StartScanButton
            view={status.data}
            variant="outline"
            className={PHONE_WIDE_ACTION}
            onStart={() => scan.start.mutate()}
            pending={scan.start.isPending}
          />
        }
      />
      {tidyUp.dialog}
      {songNames.dialog}
    </div>
  );
}
