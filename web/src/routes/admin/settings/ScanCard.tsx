import type { ReactNode } from "react";
import { Link, Navigate } from "react-router";
import { FolderSearch } from "lucide-react";

import { ScanRunning, StartScanButton } from "@/components/blocks/scan-panel";
import { useScanStatus, useStartScan } from "@/hooks/useLibraryScan";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { PageHeader } from "@/components/primitives/page-header";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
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
import { SCAN_REVIEW_PATH } from "@/lib/scanReview";
import { foldersNotFound, scanChip } from "@/lib/status";
import { settingsHref, settingsSection } from "@/routes/admin/settings/sections";

const LIBRARY_PATH = settingsSection("library").path;
const SCAN_PAGE = `${LIBRARY_PATH}/scan`;

type Pending = NonNullable<HomeView["attention"]["review_pending"]>;

const COUNTS = [
  { key: "total_seen", word: "seen" },
  { key: "confident", word: "adopted" },
  { key: "needs_review", word: "sent to review" },
  { key: "no_match", word: "no match" },
  { key: "deferred", word: "deferred" },
] as const satisfies readonly { key: keyof ScanStatusView; word: string }[];

// The review row names this many folders, then counts the rest.
const NAMED_FOLDERS = 3;

function countsLine(view: ScanStatusView): string {
  const counts = COUNTS.filter(({ key }) => view[key] > 0).map(
    ({ key, word }) => `${formatCount(view[key])} ${word}`,
  );
  const took =
    view.started_at != null && view.finished_at != null
      ? [`took ${formatElapsed(view.finished_at - view.started_at)}`]
      : [];
  return [...counts, ...took].join(" · ");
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
      : foldersNotFound(view);
  return (
    <SettingsRow
      leading={<RowTile icon={FolderSearch} />}
      title={lastScanTitle(view, layout)}
      {...(ran ? { chip: scanChip(view) } : {})}
      detail={countsLine(view)}
      reason={reason}
    />
  );
}

function ReviewRow({ pending }: { pending: Pending }) {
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
              <Button asChild className={DESKTOP_ROW_ACTION}>
                <Link to={SCAN_REVIEW_PATH}>{`Review ${formatCount(pending.count)}`}</Link>
              </Button>
            ),
          }
        : {})}
    />
  );
}

function ReviewButton({ pending }: { pending: Pending }) {
  return (
    <div className="px-4 py-3">
      <Button asChild className="h-11 w-full text-body-m font-medium">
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

type StartScan = ReturnType<typeof useStartScan>;

function ScanBody({ scan }: { scan: StartScan }) {
  const layout = useLayout();
  const status = useScanStatus();
  const pending = usePending();
  const { start, failed } = scan;
  const view = status.data;
  const phone = layout === "phone";

  if (view === undefined) {
    return status.isError ? (
      <RowError error={status.error} fallback="Couldn't load the scan status." />
    ) : (
      <Skeleton aria-hidden className="h-32 w-full rounded-lg" />
    );
  }
  const running = view.state === "running";
  const startError = failed ? (
    <RowError error={start.error} fallback="Couldn't start the scan." />
  ) : null;

  return (
    <div className="flex flex-col gap-4">
      {phone ? null : startError}
      {running ? (
        <ScanRunning view={view} nowMs={Date.now()} />
      ) : (
        <div className={SETTINGS_CARD}>
          <LastScanRow view={view} />
          {pending === null ? null : <ReviewRow pending={pending} />}
          {pending !== null && phone ? <ReviewButton pending={pending} /> : null}
        </div>
      )}
      {phone && !running ? (
        <>
          <StartScanButton
            view={view}
            variant="outline"
            className="h-11 w-full text-body-m font-medium"
            onStart={() => start.mutate()}
            pending={start.isPending}
          />
          {startError}
        </>
      ) : null}
    </div>
  );
}

const SCAN_CAPTION =
  "Adds what is already on disk. Keeps the best copy of an album and deletes the others.";

/** Settings › Library's Library scan group from `lg`: the last run, and the review waiting. */
export function ScanCard() {
  const status = useScanStatus();
  const scan = useStartScan();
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
      <ScanBody scan={scan} />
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
  const layout = useLayout();
  const scan = useStartScan();
  if (layout === "desktop") {
    return <Navigate to={settingsHref("library", "library-scan")} replace />;
  }
  return (
    <div className="flex flex-col gap-4">
      <PageHeader title="Library scan" back={{ label: "Library", to: LIBRARY_PATH }} />
      <p className="-mt-2 text-small text-muted-foreground">{SCAN_CAPTION}</p>
      <ScanBody scan={scan} />
    </div>
  );
}
