import type { ReactNode } from "react";
import { Navigate } from "react-router";
import { Eye } from "lucide-react";

import type { CleanupSettingsView } from "@/lib/api";
import { cleanupMode } from "@/lib/cleanup";
import { settingsHref, settingsSection } from "@/lib/settingsSections";
import { factChip } from "@/lib/status/chip";
import { useLayout } from "@/hooks/useLayout";
import { PageHeader } from "@/components/primitives/page-header";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import { EditPaneButton } from "@/components/blocks/edit-pane";
import { useEditPane, usePaneToggle } from "@/components/blocks/edit-pane-state";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { Skeleton } from "@/components/ui/skeleton";
import { CleanupForm } from "@/routes/admin/settings/cleanup/cleanup-form";
import {
  useCleanupQueries,
  useCleanupSettings,
} from "@/routes/admin/settings/cleanup/cleanup-queries";
import {
  MODE_LABELS,
  countsSummary,
  phoneLine,
  runsSummary,
} from "@/routes/admin/settings/cleanup/cleanup-words";
import { SummaryLastRun } from "@/routes/admin/settings/cleanup/last-run";
import {
  RunRefusal,
  RunReportButton,
  RunStanding,
} from "@/routes/admin/settings/cleanup/run-report";
import { useCleanupForm } from "@/routes/admin/settings/cleanup/useCleanupForm";
import { useRunReport } from "@/routes/admin/settings/cleanup/useRunReport";

const LIBRARY_PATH = settingsSection("library").path;

function SummaryRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid min-h-12 grid-cols-[120px_minmax(0,1fr)] items-center gap-4 px-4 py-3">
      <span className="text-body text-muted-foreground">{label}</span>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

function CleanupSummary({ settings }: { settings: CleanupSettingsView }) {
  const mode = cleanupMode(settings);
  return (
    <>
      <SummaryRow label="Mode">
        {mode === "delete" ? (
          <StatusChip
            status={factChip("failed", MODE_LABELS.delete)}
            variant="line"
            className="text-body"
          />
        ) : (
          <span className="text-body">{MODE_LABELS[mode]}</span>
        )}
      </SummaryRow>
      <SummaryRow label="Runs">
        <span className="text-body">{runsSummary(settings)}</span>
      </SummaryRow>
      <SummaryRow label="Counts">
        <span className="text-body">{countsSummary(settings)}</span>
      </SummaryRow>
    </>
  );
}

/**
 * Settings › Library's watched-media cleanup from `lg`: its policy and last run
 * as four summary lines; Edit opens the form, its warning and Run report now in
 * place of all but the last run.
 */
export function CleanupCard() {
  const queries = useCleanupQueries();
  const runReport = useRunReport();
  const pane = useEditPane("cleanup");
  const edit = useCleanupForm(queries, pane.close);
  const { toggle, discardDialog } = usePaneToggle(pane, {
    isDirty: edit.cleanupForm.isDirty,
    onDiscard: edit.discard,
  });
  const settings = queries.settings.data;
  return (
    <SettingsGroup
      anchor="cleanup"
      title="Watched-media cleanup"
      drawn
      actions={<EditPaneButton pane={pane} toggle={toggle} title="cleanup" />}
    >
      <RunRefusal report={runReport} />
      {queries.settings.error ? (
        <RowError error={queries.settings.error} fallback="Couldn't load the cleanup policy." />
      ) : settings === undefined ? (
        <Skeleton aria-hidden className="h-56 w-full rounded-lg" />
      ) : (
        <div className={SETTINGS_CARD}>
          {pane.open ? (
            <div className="px-4 py-4">
              <CleanupForm
                edit={edit}
                phone={false}
                footer={
                  <div className="flex flex-wrap items-center gap-3">
                    <RunReportButton report={runReport} className={DESKTOP_ROW_ACTION} />
                    <span className="text-small text-muted-foreground">
                      Music is never deleted.
                    </span>
                  </div>
                }
              />
            </div>
          ) : (
            <CleanupSummary settings={settings} />
          )}
          <SummaryRow label="Last run">
            <SummaryLastRun runs={queries.runs} />
            <RunStanding report={runReport} runs={queries.runs} />
          </SummaryRow>
        </div>
      )}
      {discardDialog}
    </SettingsGroup>
  );
}

/** Settings › Library's watched-media cleanup below `lg`: one row pushing the cleanup's page. */
export function CleanupSummaryRow() {
  const settings = useCleanupSettings().data;
  const mode = settings === undefined ? null : cleanupMode(settings);
  return (
    <SettingsGroup anchor="cleanup" title="Watched-media cleanup" drawn>
      <div className={SETTINGS_CARD}>
        <SettingsRow
          leading={<RowTile icon={Eye} />}
          title={mode === null ? "Watched-media cleanup" : MODE_LABELS[mode]}
          detail={
            settings === undefined ? "Deletes what your household watched" : phoneLine(settings)
          }
          to={`${LIBRARY_PATH}/cleanup`}
        />
      </div>
    </SettingsGroup>
  );
}

/** The phone's Cleanup page, pushed from Settings › Library; from `lg` the group is on Library. */
export function CleanupPage() {
  const layout = useLayout();
  const queries = useCleanupQueries();
  const edit = useCleanupForm(queries);
  const runReport = useRunReport();
  if (layout === "desktop") {
    return <Navigate to={settingsHref("library", "cleanup")} replace />;
  }
  return (
    <div className="flex flex-col gap-4">
      <PageHeader title="Cleanup" back={{ label: "Library", to: LIBRARY_PATH }} />
      <p className="-mt-2 text-small text-muted-foreground">
        Deletes movies and episodes your household watched on Plex. Music is never deleted.
      </p>
      <CleanupForm edit={edit} phone />
      <div>
        <RunReportButton report={runReport} className="h-11 w-full text-body-m font-medium" />
        <RunRefusal report={runReport} />
        <RunStanding report={runReport} runs={queries.runs} />
      </div>
    </div>
  );
}
