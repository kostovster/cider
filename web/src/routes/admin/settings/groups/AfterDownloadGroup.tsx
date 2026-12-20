import { useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronRight } from "lucide-react";
import { toast } from "sonner";

import { api, errorMessage } from "@/lib/api";
import type { ApplyCutoffView, DownloadSettingsView, ReconcileSettingsView } from "@/lib/api";
import { formatCountOf, formatList } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { useAutosaveSwitch } from "@/hooks/useAutosaveSwitch";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { SettingsSwitchRow } from "@/components/blocks/settings-switch-row";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";

const STOP_SEARCHING = "Stop searching once upgrades are done";
const REMOVE_FAILED = {
  desktop: "Remove failed downloads from the client",
  phone: "Remove failed downloads",
} as const satisfies Record<Layout, string>;
const STOP_SEARCHING_LINE =
  "A title stops being searched when it reaches its profile's “Upgrade until” quality.";
const APPLY = "Apply now";
const ROW = "px-4 py-2.5 lg:py-3";
const MOVIES = { one: "movie", many: "movies" } as const;
const EPISODES = { one: "episode", many: "episodes" } as const;
const MOVIES_AND_EPISODES = { one: "movie and episode", many: "movies and episodes" } as const;
const SEASONS = { one: "season", many: "seasons" } as const;
const ALBUMS = { one: "album", many: "albums" } as const;

export function AfterDownloadGroup() {
  return (
    <div className={SETTINGS_CARD}>
      <DownloadSettingsSwitches />
      <RemoveFailedSwitch />
    </div>
  );
}

function DownloadSettingsSwitches() {
  const layout = useLayout();
  const row = useQuery({
    queryKey: queryKeys.downloadSettings(),
    queryFn: ({ signal }) => api.getDownloadSettings(signal),
  });
  const stopSearching = useAutosaveSwitch<DownloadSettingsView>({
    id: "unmonitor-at-cutoff",
    label: STOP_SEARCHING,
    rowKey: queryKeys.downloadSettings(),
    read: (settings) => settings.unmonitor_at_cutoff,
    persist: {
      kind: "whole-row",
      fetchFresh: () => api.getDownloadSettings(),
      write: ({ updated_at: _updatedAt, ...fresh }, next) =>
        api.updateDownloadSettings({ ...fresh, unmonitor_at_cutoff: next }),
    },
  });

  if (row.isLoadingError) {
    return (
      <UnreadRow
        label={STOP_SEARCHING}
        message="Couldn't load the download settings."
        layout={layout}
        // refetch never rejects; a failure renders this row again.
        onRetry={() => void row.refetch()}
      />
    );
  }
  const on = stopSearching.checked === true;
  if (layout === "phone") {
    return (
      <>
        <div className={ROW}>
          <SettingsSwitchRow
            id="unmonitor-at-cutoff"
            label={STOP_SEARCHING}
            state={stopSearching}
          />
        </div>
        <ApplyNow on={on} layout={layout} />
      </>
    );
  }
  return (
    <div className={ROW}>
      <SettingsSwitchRow
        id="unmonitor-at-cutoff"
        label={STOP_SEARCHING}
        description={STOP_SEARCHING_LINE}
        state={stopSearching}
      />
      <ApplyNow on={on} layout={layout} />
    </div>
  );
}

function UnreadRow({
  label,
  message,
  layout,
  onRetry,
}: {
  label: string;
  message: string;
  layout: Layout;
  onRetry: () => void;
}) {
  return (
    <div className={ROW}>
      <div className="flex min-h-8 items-center justify-between gap-4">
        <div className="min-w-0">
          <p className="text-body-m lg:text-body">{label}</p>
          <p role="alert" className="text-small text-status-failed">
            {message}
          </p>
        </div>
        <Button
          variant="outline"
          className={layout === "desktop" ? DESKTOP_ROW_ACTION : "h-11 px-3 text-body"}
          onClick={onRetry}
        >
          Retry
        </Button>
      </div>
    </div>
  );
}

function cutoffParts(counts: ApplyCutoffView): string[] {
  const titles = counts.movies + counts.episodes;
  const titleNoun =
    counts.movies === 0 ? EPISODES : counts.episodes === 0 ? MOVIES : MOVIES_AND_EPISODES;
  return [
    titles > 0 ? formatCountOf(titles, titleNoun) : null,
    counts.seasons > 0 ? formatCountOf(counts.seasons, SEASONS) : null,
    counts.albums > 0 ? formatCountOf(counts.albums, ALBUMS) : null,
  ].filter((part) => part !== null);
}

function cutoffCounts(counts: ApplyCutoffView): string | null {
  const parts = cutoffParts(counts);
  return parts.length === 0 ? null : parts.join(", ");
}

function doneAlready(counts: ApplyCutoffView): string | null {
  const parts = cutoffParts(counts);
  if (parts.length === 0) {
    return null;
  }
  return `${formatList(parts)} ${counts.movies + counts.episodes + counts.seasons + counts.albums === 1 ? "is" : "are"} done already`;
}

// Mounted whether or not the switch is on: mounting it only once the switch reads on
// creates the preview query mid-render, which re-renders the switch's cache subscriber.
function ApplyNow({ on, layout }: { on: boolean; layout: Layout }) {
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const preview = useQuery({
    queryKey: queryKeys.cutoffPreview(),
    queryFn: () => api.applyCutoff({ dryRun: true }),
    enabled: on,
  });
  const counts = preview.data === undefined ? undefined : cutoffCounts(preview.data);

  const apply = async (items: string) => {
    try {
      await confirm({
        title: "Stop searching these?",
        description: `cider stops watching ${items}, which already have the best quality you asked for.`,
        confirmLabel: "Stop searching",
        action: async () => {
          const applied = await api.applyCutoff({ dryRun: false });
          // invalidateQueries never rejects; a failed refetch shows in that query's own error state.
          void queryClient.invalidateQueries();
          toast.success(`Unmonitored ${cutoffCounts(applied) ?? "nothing new"}`, {
            description: applied.sweep_id
              ? `Sweep ${applied.sweep_id}: examples/sql/undo-cutoff-sweep.sql in cider's source undoes it by this id.`
              : undefined,
          });
        },
      });
    } catch (err) {
      // Only an apply whose dialog another confirm replaced fails out here.
      if (!(err instanceof ConfirmCancelledError)) {
        toast.error(errorMessage(err, "The cutoff could not be applied."));
      }
    }
  };

  const error = preview.isError ? (
    <RowError error={preview.error} fallback="cider could not count what is done already." />
  ) : null;
  const line =
    preview.data === undefined
      ? preview.isError
        ? null
        : "Counting…"
      : layout === "phone"
        ? (counts ?? "Nothing is done yet")
        : (doneAlready(preview.data) ?? "Nothing is done yet");

  if (!on) {
    return null;
  }
  if (layout === "phone") {
    return (
      <div>
        {counts == null ? (
          <div className="flex min-h-14 flex-col justify-center px-4 py-2.5">
            <span className="block text-body-m">{APPLY}</span>
            {line === null ? null : (
              <span className="block text-small text-muted-foreground">{line}</span>
            )}
          </div>
        ) : (
          <button
            type="button"
            // Fire-and-forget is safe: apply never rejects; a failure shows in its dialog,
            // or as a toast when another confirm replaced it.
            onClick={() => void apply(counts)}
            className="flex min-h-14 w-full items-center justify-between gap-4 px-4 py-2.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
          >
            <span className="min-w-0">
              <span className="block text-body-m">{APPLY}</span>
              <span className="block text-small text-muted-foreground">{line}</span>
            </span>
            <ChevronRight aria-hidden className="size-6 shrink-0 text-muted-foreground" />
          </button>
        )}
        {error ? <div className="px-4 pb-2.5">{error}</div> : null}
        {dialog}
      </div>
    );
  }
  return (
    <div className="mt-2 flex min-h-9 items-center justify-between gap-6">
      <div className="min-w-0">
        {line === null ? null : <p className="text-small">{line}</p>}
        {error}
      </div>
      {counts == null ? null : (
        <Button
          variant="outline"
          className={DESKTOP_ROW_ACTION}
          // Fire-and-forget is safe: apply never rejects; a failure shows in its dialog,
          // or as a toast when another confirm replaced it.
          onClick={() => void apply(counts)}
        >
          {APPLY}
        </Button>
      )}
      {dialog}
    </div>
  );
}

function RemoveFailedSwitch() {
  const layout = useLayout();
  const row = useQuery({
    queryKey: queryKeys.reconcileSettings(),
    queryFn: ({ signal }) => api.getReconcileSettings(signal),
  });
  const state = useAutosaveSwitch<ReconcileSettingsView>({
    id: "remove-failed",
    label: REMOVE_FAILED.desktop,
    rowKey: queryKeys.reconcileSettings(),
    read: (settings) => settings.remove_failed_from_client,
    persist: {
      kind: "whole-row",
      fetchFresh: () => api.getReconcileSettings(),
      write: ({ updated_at: _updatedAt, ...fresh }, next) =>
        api.updateReconcileSettings({ ...fresh, remove_failed_from_client: next }),
    },
  });

  if (row.isLoadingError) {
    return (
      <UnreadRow
        label={REMOVE_FAILED[layout]}
        message="Couldn't load the failed-download settings."
        layout={layout}
        // refetch never rejects; a failure renders this row again.
        onRetry={() => void row.refetch()}
      />
    );
  }
  return (
    <div className={ROW}>
      <SettingsSwitchRow id="remove-failed" label={REMOVE_FAILED[layout]} state={state} />
    </div>
  );
}
