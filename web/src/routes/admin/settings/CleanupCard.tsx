import { useMemo, useRef, useState, type ReactNode } from "react";
import { Navigate } from "react-router";
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { Controller, useWatch, type Control } from "react-hook-form";
import { z } from "zod";
import { ChevronRight, Eye, TriangleAlert } from "lucide-react";

import { api } from "@/lib/api";
import type {
  CleanupAccount,
  CleanupRunView,
  CleanupSettingsView,
  ManualCleanupRun,
} from "@/lib/api";
import {
  formatBytes,
  formatCount,
  formatCountOf,
  formatList,
  formatUnixDayAt,
  formatUnixDayTime,
  lowerFirst,
  wholeDaysSince,
} from "@/lib/format";
import { cleanupMode, type CleanupMode } from "@/lib/cleanup";
import { queryKeys } from "@/lib/queryKeys";
import { episodeCode } from "@/lib/seriesMeta";
import { factChip } from "@/lib/status";
import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { useSettingsForm } from "@/hooks/useSettingsForm";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { PageHeader } from "@/components/primitives/page-header";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Segment } from "@/components/primitives/segment";
import { StatusChip } from "@/components/primitives/status-chip";
import { EditPaneButton } from "@/components/blocks/edit-pane";
import { useEditPane, usePaneToggle } from "@/components/blocks/edit-pane-state";
import { SaveBar } from "@/components/blocks/save-bar";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { settingsHref, settingsSection } from "@/routes/admin/settings/sections";

const MODE_LABELS = {
  off: "Off",
  report: "Report only",
  delete: "Delete watched",
} as const satisfies Record<CleanupMode, string>;

const MODES = (["off", "report", "delete"] as const).map((value) => ({
  value,
  label: MODE_LABELS[value],
  ...(value === "delete" ? { danger: true } : {}),
}));

const PHONE_MODES = MODES.map((option) =>
  option.value === "delete" ? { ...option, label: "Delete" } : option,
);

type QuorumRule = CleanupSettingsView["watch_quorum_rule"];

const QUORUM_RULES = [
  { value: "half", label: "At least half" },
  { value: "any_two", label: "Any two" },
] as const satisfies readonly { value: QuorumRule; label: string }[];

const QUORUM_RULE_CAPTIONS = {
  half: "The bar is half the ticked accounts, rounded up, and never fewer than 2 unless you tick only one.",
  any_two: "Any 2 of the ticked accounts are enough, or the one account when you tick only one.",
} as const satisfies Record<QuorumRule, string>;

const RUN_POLL_MS = 3_000;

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

// The full report lists at most this many items; the rest are counted.
const REPORT_CAP = 50;

// `weekday` is 0 (Monday) through 6 (Sunday).
const WEEKDAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

const LIBRARY_PATH = settingsSection("library").path;

const schema = z.object({
  mode: z.enum(["off", "report", "delete"]),
  scheduleTime: z.string().regex(/^([01]\d|2[0-3]):[0-5]\d$/, "Use HH:MM (24-hour)"),
  marginHours: z.string().regex(/^[1-9]\d*$/, "At least 1 hour"),
  accountIds: z.array(z.string()),
  quorumRule: z.enum(["half", "any_two"]),
});

type FormValues = z.input<typeof schema>;

function cadenceDay({ cadence, weekday }: CleanupSettingsView): string {
  if (cadence !== "weekly") return "Daily";
  const day = typeof weekday === "number" ? WEEKDAYS[weekday] : undefined;
  return day ? `Every ${day}` : "Weekly";
}

function cadenceLead(settings: CleanupSettingsView): string {
  return `${cadenceDay(settings)} at`;
}

function cadenceWord({ cadence }: CleanupSettingsView): string {
  return cadence === "weekly" ? "every week" : "every day";
}

// Thrown when the stored mode left Delete watched after the form loaded it.
class ModeChangedElsewhere extends Error {}

function toValues(settings: CleanupSettingsView): FormValues {
  return {
    mode: cleanupMode(settings),
    scheduleTime: settings.schedule_time,
    marginHours: String(settings.margin_hours),
    accountIds: settings.watch_accounts.map((account) => String(account.id)),
    quorumRule: settings.watch_quorum_rule,
  };
}

function reportSize(run: CleanupRunView): number {
  return run.report.movies.length + run.report.episodes.length;
}

function reportBytes(run: CleanupRunView): number {
  return (
    run.report.movies.reduce((sum, movie) => sum + movie.bytes, 0) +
    run.report.episodes.reduce((sum, episode) => sum + episode.bytes, 0)
  );
}

function runOutcome(run: CleanupRunView): string {
  if (run.report.reason) {
    return `Stopped: ${run.report.reason}`;
  }
  const size = reportSize(run);
  if (size === 0) {
    return run.mode === "execute" ? "Deleted nothing" : "Found nothing to delete";
  }
  const items = `${formatCountOf(size, { one: "item", many: "items" })} · ${formatBytes(reportBytes(run))}`;
  return run.mode === "execute" ? `Deleted ${items}` : `Would delete ${items}`;
}

function runsHistory(runs: readonly CleanupRunView[], nowMs: number): string | null {
  const deleting = runs.find((run) => run.mode === "execute" && reportSize(run) > 0);
  if (deleting !== undefined) {
    return `Last deleted something ${lowerFirst(formatUnixDayAt(deleting.ran_at, nowMs))}`;
  }
  const oldest = runs.at(-1);
  if (oldest === undefined) {
    return null;
  }
  // The runs cover the oldest one's day through today.
  const days = formatCountOf(wholeDaysSince(oldest.ran_at, nowMs) + 1, {
    one: "day",
    many: "days",
  });
  return `Nothing deleted in the last ${days}`;
}

function lastRunFinding(runs: readonly CleanupRunView[]): string {
  const last = runs[0];
  if (last === undefined) {
    return "No run has happened yet.";
  }
  if (last.report.reason) {
    return "The last run stopped before it planned anything.";
  }
  const size = reportSize(last);
  if (size === 0) {
    return "The last run found nothing to delete.";
  }
  const items = formatCountOf(size, { one: "item", many: "items" });
  return last.mode === "execute"
    ? `The last run deleted ${items}.`
    : `The last run would have deleted ${items}.`;
}

function sameIds(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && [...a].sort().join() === [...b].sort().join();
}

// The server's bar, only while the form holds the accounts and the rule it was derived from.
function quorumOf(
  settings: CleanupSettingsView,
  ticked: readonly string[],
  rule: QuorumRule,
): number | null {
  const saved = settings.watch_accounts.map((account) => String(account.id));
  return sameIds(saved, ticked) && rule === settings.watch_quorum_rule
    ? settings.watch_quorum
    : null;
}

function QuorumBox({
  quorum,
  ticked,
  margin,
  rule,
}: {
  quorum: number | null;
  ticked: number;
  margin: string;
  rule: QuorumRule;
}) {
  const accounts = formatCountOf(ticked, { one: "account", many: "accounts" });
  const sentence =
    ticked === 0
      ? "Tick the accounts whose watches count."
      : quorum === null
        ? `Save to see how many of these ${accounts} must have watched an item.`
        : `An item is deleted once ${formatCount(quorum)} of these ${accounts} have watched it, ${margin} hours after the latest of those watches.`;
  return (
    <div className="rounded-lg border border-border bg-card px-4 py-3">
      <p className="text-body-m font-medium lg:text-body" aria-live="polite">
        {sentence}
      </p>
      <p className="mt-1 text-small text-muted-foreground">{QUORUM_RULE_CAPTIONS[rule]}</p>
    </div>
  );
}

// Below `xl` the 200 px label column leaves the controls too little room, so the label
// sits above them.
function KvRow({
  label,
  children,
  aside,
  labelOffset,
}: {
  label: string;
  children: ReactNode;
  aside?: ReactNode;
  labelOffset?: "xl:pt-2" | "xl:pt-3";
}) {
  return (
    <div
      className={cn(
        "grid min-h-14 grid-cols-1 gap-2 px-4 py-3 xl:grid-cols-[200px_minmax(0,1fr)_auto] xl:gap-4",
        labelOffset === undefined ? "xl:items-center" : "xl:items-start",
      )}
    >
      <span className={cn("text-body text-muted-foreground", labelOffset)}>{label}</span>
      <div className="min-w-0">{children}</div>
      {aside ?? <span className="max-xl:hidden" />}
    </div>
  );
}

function SummaryRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid min-h-12 grid-cols-[120px_minmax(0,1fr)] items-center gap-4 px-4 py-3">
      <span className="text-body text-muted-foreground">{label}</span>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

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

type Runs = UseQueryResult<CleanupRunView[]>;

function shownRun(runs: Runs): CleanupRunView | undefined {
  return runs.isError ? undefined : runs.data?.[0];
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

function PhoneLastRun({ runs }: { runs: Runs }) {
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

function SummaryLastRun({ runs, report }: { runs: Runs; report: RunReport }) {
  const [open, setOpen] = useState(false);
  return (
    <SummaryRow label="Last run">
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
      <RunStanding report={report} runs={runs} />
    </SummaryRow>
  );
}

function useCleanupQueries() {
  const settings = useQuery({
    queryKey: queryKeys.cleanupSettings(),
    queryFn: ({ signal }) => api.getCleanupSettings(signal),
  });
  const runs = useQuery({
    queryKey: queryKeys.cleanupRuns(),
    queryFn: ({ signal }) => api.listCleanupRuns(signal),
  });
  // Live Plex accounts for the picker; a 409 (Plex not connected) is expected, and
  // the picker then offers the saved and last-run accounts.
  const accounts = useQuery({
    queryKey: queryKeys.cleanupAccounts(),
    queryFn: ({ signal }) => api.listCleanupAccounts(signal),
    retry: false,
  });
  return { settings, runs, accounts };
}

// The latest run started by hand, followed while it runs; its report is read once it ends.
function useManualRun() {
  const queryClient = useQueryClient();
  return useQuery({
    queryKey: queryKeys.manualCleanupRun(),
    queryFn: async ({ signal }) => {
      const before = queryClient.getQueryData<ManualCleanupRun>(queryKeys.manualCleanupRun());
      const run = await api.getManualCleanupRun(signal);
      if (before?.state === "running" && run.state !== "running") {
        // invalidateQueries never rejects; a failed refetch shows in that query's own error.
        void queryClient.invalidateQueries({ queryKey: queryKeys.cleanupRuns() });
        void queryClient.invalidateQueries({ queryKey: queryKeys.cleanupAccounts() });
      }
      return run;
    },
    refetchInterval: (query) => (query.state.data?.state === "running" ? RUN_POLL_MS : false),
  });
}

function useRunReport() {
  const queryClient = useQueryClient();
  const run = useManualRun();
  const start = useMutation({
    mutationFn: () => api.startCleanup("report"),
    onSuccess: async (started) => {
      // A read sent before the start would put its older answer over this one.
      await queryClient.cancelQueries({ queryKey: queryKeys.manualCleanupRun() });
      queryClient.setQueryData(queryKeys.manualCleanupRun(), started);
    },
    onError: () => {
      // Fire-and-forget is safe: invalidateQueries never rejects.
      void showRefusingRun();
    },
  });
  // A run started elsewhere shows in place of the refusal it caused.
  const showRefusingRun = async () => {
    const queryKey = queryKeys.manualCleanupRun();
    await queryClient.invalidateQueries({ queryKey });
    if (queryClient.getQueryData<ManualCleanupRun>(queryKey)?.state === "running") {
      start.reset();
    }
  };
  return {
    run,
    isBusy: run.data?.state === "running" || start.isPending,
    refusal: start.error,
    start: () => start.mutate(),
  };
}

type RunReport = ReturnType<typeof useRunReport>;

function RunReportButton({ report, className }: { report: RunReport; className: string }) {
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

function RunRefusal({ report }: { report: RunReport }) {
  return report.refusal === null ? null : (
    <RowError error={report.refusal} fallback="The report could not run." />
  );
}

type RunningCleanup = Extract<ManualCleanupRun, { state: "running" }>;

function RunStanding({ report, runs }: { report: RunReport; runs: Runs }) {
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
      {run?.state === "unsaved"
        ? fieldError(`${formatUnixDayAt(run.ended_at, nowMs)} · ${run.message}`)
        : null}
      {isError ? (
        <RowError error={error} fallback="Couldn't check whether a report is running." />
      ) : null}
    </div>
  );
}

type CleanupQueries = ReturnType<typeof useCleanupQueries>;

function useKnownAccounts({ settings, runs, accounts }: CleanupQueries): CleanupAccount[] {
  const saved = settings.data?.watch_accounts;
  return useMemo<CleanupAccount[]>(() => {
    const byId = new Map<number, string>();
    for (const account of saved ?? []) byId.set(account.id, account.name);
    for (const account of runs.data?.[0]?.report.accounts ?? []) byId.set(account.id, account.name);
    for (const account of accounts.data ?? []) byId.set(account.id, account.name);
    return [...byId.entries()]
      .map(([id, name]) => ({ id, name }))
      .sort((a, b) => a.name.localeCompare(b.name));
  }, [saved, runs.data, accounts.data]);
}

function useCleanupForm(
  queries: CleanupQueries,
  knownAccounts: CleanupAccount[],
  afterSave: () => void,
) {
  const queryClient = useQueryClient();
  // The stored mode the Delete watched confirm was accepted over, until the form's mode
  // leaves Delete watched, a save or a discard.
  const confirmedOver = useRef<CleanupMode | null>(null);
  const cleanupForm = useSettingsForm({
    guardId: "library.cleanup",
    guardLabel: "Watched-media cleanup",
    schema,
    query: queries.settings,
    toValues,
    fetchFresh: () => api.getCleanupSettings(),
    save: (values, fresh) => {
      const stored = cleanupMode(fresh);
      // Moving the stored row into Delete watched needs a confirm given over that stored mode.
      if (values.mode === "delete" && stored !== "delete" && confirmedOver.current !== stored) {
        // Fire-and-forget is safe: invalidateQueries never rejects.
        void queryClient.invalidateQueries({ queryKey: queryKeys.cleanupSettings() });
        throw new ModeChangedElsewhere(
          `Cleanup was switched to ${MODE_LABELS[stored]} elsewhere. Discard to load it, then choose Delete watched again.`,
        );
      }
      const nameFor = new Map(knownAccounts.map((account) => [String(account.id), account.name]));
      return api.updateCleanupSettings({
        enabled: values.mode !== "off",
        report_only: values.mode !== "delete",
        cadence: fresh.cadence,
        schedule_time: values.scheduleTime,
        weekday: fresh.weekday ?? null,
        margin_hours: Number(values.marginHours),
        watch_accounts: values.accountIds.map((id) => ({
          id: Number(id),
          name: nameFor.get(id) ?? id,
        })),
        watch_quorum_rule: values.quorumRule,
      });
    },
    invalidate: [queryKeys.cleanupSettings()],
    onSaved: () => {
      confirmedOver.current = null;
      afterSave();
    },
    mapServerError: (err) => (err instanceof ModeChangedElsewhere ? { mode: err.message } : null),
  });
  return { cleanupForm, confirmedOver };
}

function useCleanupEdit(queries: CleanupQueries, afterSave: () => void = () => undefined) {
  const knownAccounts = useKnownAccounts(queries);
  const { cleanupForm, confirmedOver } = useCleanupForm(queries, knownAccounts, afterSave);
  const discard = () => {
    confirmedOver.current = null;
    cleanupForm.discard();
  };
  return { queries, knownAccounts, cleanupForm, confirmedOver, discard };
}

type CleanupEdit = ReturnType<typeof useCleanupEdit>;

type FormControl = Control<FormValues, unknown, z.output<typeof schema>>;

function AccountsPicker({
  control,
  accounts,
  phone,
}: {
  control: FormControl;
  accounts: CleanupAccount[];
  phone: boolean;
}) {
  return (
    <Controller
      control={control}
      name="accountIds"
      render={({ field }) =>
        accounts.length === 0 ? (
          <p className="px-4 py-3 text-small text-muted-foreground lg:px-0">
            No Plex accounts found yet. Run a report to list them.
          </p>
        ) : (
          <div className={phone ? SETTINGS_CARD : "grid grid-cols-2 gap-x-4 xl:grid-cols-3"}>
            {accounts.map((account) => {
              const id = String(account.id);
              return (
                <label
                  key={id}
                  className={cn(
                    "flex min-h-11 items-center gap-3",
                    phone && "min-h-14 flex-row-reverse justify-between px-4",
                  )}
                >
                  <Checkbox
                    checked={field.value.includes(id)}
                    onCheckedChange={(next) =>
                      field.onChange(
                        next ? [...field.value, id] : field.value.filter((value) => value !== id),
                      )
                    }
                    aria-label={account.name}
                  />
                  <span className="truncate text-body-m lg:text-body">{account.name}</span>
                </label>
              );
            })}
          </div>
        )
      }
    />
  );
}

function ModeNotes({
  mode,
  error,
  confirmError,
}: {
  mode: CleanupMode;
  error: string | undefined;
  confirmError: unknown;
}) {
  return (
    <>
      <div role="status">
        {mode === "delete" ? (
          <p className="mt-2 flex items-start gap-2 text-small text-status-failed">
            <TriangleAlert className="mt-0.5 size-4 shrink-0 max-lg:hidden" aria-hidden />
            <span>Deleted files can&apos;t be recovered.</span>
          </p>
        ) : null}
      </div>
      {error === undefined ? null : (
        <p role="alert" className="mt-2 text-small text-status-failed">
          {error}
        </p>
      )}
      {confirmError === null ? null : (
        <RowError error={confirmError} fallback="Couldn't open the Delete watched confirm." />
      )}
    </>
  );
}

function fieldError(message: string | undefined) {
  return message === undefined ? null : (
    <p role="alert" className="mt-1 text-small text-status-failed">
      {message}
    </p>
  );
}

interface CleanupParts {
  settings: CleanupSettingsView;
  runs: Runs;
  mode: ReactNode;
  timeInput: ReactNode;
  marginInput: ReactNode;
  accounts: ReactNode;
  ticked: number;
  known: number;
  quorumRule: ReactNode;
  ruleCaption: string;
  quorumBox: ReactNode;
  timeError: ReactNode;
  marginError: ReactNode;
}

function PhoneGroup({
  label,
  count,
  children,
}: {
  label: string;
  count?: string;
  children: ReactNode;
}) {
  return (
    <section aria-label={label} className="mt-2 flex flex-col gap-2">
      <div className="flex min-h-6 items-center justify-between gap-3">
        <h2 className="text-small font-semibold text-muted-foreground">{label}</h2>
        {count === undefined ? null : (
          <span className="text-caption text-muted-foreground">{count}</span>
        )}
      </div>
      {children}
    </section>
  );
}

function PhoneCleanup({ parts }: { parts: CleanupParts }) {
  return (
    <>
      <div>{parts.mode}</div>
      <PhoneGroup label="When">
        <div className={SETTINGS_CARD}>
          <div className="flex min-h-14 items-center justify-between gap-3 px-4 py-2.5">
            <span className="text-body-m">{cadenceLead(parts.settings)}</span>
            {parts.timeInput}
          </div>
          <div className="flex min-h-14 items-center justify-between gap-3 px-4 py-2.5">
            <span className="text-body-m">Hours after the last watch</span>
            {parts.marginInput}
          </div>
        </div>
        {parts.timeError}
        {parts.marginError}
      </PhoneGroup>
      <PhoneGroup label="Accounts that count" count={`${parts.ticked} of ${parts.known}`}>
        {parts.accounts}
      </PhoneGroup>
      <PhoneGroup label="How many">
        {parts.quorumRule}
        {parts.quorumBox}
      </PhoneGroup>
      <PhoneGroup label="Last run">
        <div className={cn(SETTINGS_CARD, "px-4 py-1")}>
          <PhoneLastRun runs={parts.runs} />
        </div>
      </PhoneGroup>
    </>
  );
}

function DesktopCleanup({ parts }: { parts: CleanupParts }) {
  return (
    <div className="-mx-4 [&>*+*]:border-t [&>*+*]:border-border">
      <KvRow label="Mode" labelOffset="xl:pt-2">
        {parts.mode}
      </KvRow>
      <KvRow label="Runs">
        <div className="flex flex-wrap items-center gap-3">
          <span className="text-body">{cadenceLead(parts.settings)}</span>
          {parts.timeInput}
          <span className="text-small text-muted-foreground">server time</span>
        </div>
        {parts.timeError}
      </KvRow>
      <KvRow label="Waits">
        <div className="flex flex-wrap items-center gap-3">
          {parts.marginInput}
          <span className="text-body">hours after the last watch</span>
        </div>
        {parts.marginError}
      </KvRow>
      <KvRow label="Accounts that count" labelOffset="xl:pt-3">
        {parts.accounts}
      </KvRow>
      <KvRow label="How many" labelOffset="xl:pt-2">
        {parts.quorumRule}
        <p className="mt-2 text-small text-muted-foreground">{parts.ruleCaption}</p>
      </KvRow>
    </div>
  );
}

function CleanupForm({
  edit,
  phone,
  footer,
}: {
  edit: CleanupEdit;
  phone: boolean;
  /** What the form ends with above its save bar: the desktop pane's Run report now. */
  footer?: ReactNode;
}) {
  const { queries, knownAccounts, cleanupForm, confirmedOver } = edit;
  const { settings: settingsQuery, runs: runsQuery } = queries;
  const { confirm, dialog } = useConfirmDialog();
  const settings = settingsQuery.data;
  const { form } = cleanupForm;
  const [mode, scheduleTime, marginHours, accountIds, quorumRule] = useWatch({
    control: form.control,
    name: ["mode", "scheduleTime", "marginHours", "accountIds", "quorumRule"],
  });
  const [confirmError, setConfirmError] = useState<unknown>(null);

  if (settingsQuery.error) {
    return <RowError error={settingsQuery.error} fallback="Couldn't load the cleanup policy." />;
  }
  if (!cleanupForm.isReady || settings === undefined) {
    return <Skeleton aria-hidden className="h-64 w-full rounded-lg" />;
  }

  const quorum = quorumOf(settings, accountIds, quorumRule);
  const errors = form.formState.errors;

  const chooseDelete = async (choose: (mode: CleanupMode) => void) => {
    setConfirmError(null);
    const ticked = formatCountOf(accountIds.length, { one: "account", many: "accounts" });
    const who = quorum === null ? "the ticked accounts" : `${formatCount(quorum)} of the ${ticked}`;
    const effect =
      accountIds.length === 0
        ? `No account is ticked, so from the next run at ${scheduleTime} cider deletes nothing until you tick the accounts whose watches count.`
        : `From the next run at ${scheduleTime}, cider deletes the files of movies and episodes that ${who} watched, ${marginHours} hours after the latest watch.`;
    try {
      await confirm({
        title: `Delete watched media ${cadenceWord(settings)}?`,
        description: (
          <>
            <span className="block text-body-m text-foreground">{effect}</span>
            <span className="mt-2 block text-small text-muted-foreground">
              {`${lastRunFinding(runsQuery.data ?? [])} Music is never deleted.`}
            </span>
          </>
        ),
        icon: TriangleAlert,
        confirmLabel: "Delete watched",
        drawn: true,
      });
      confirmedOver.current = cleanupMode(settings);
      choose("delete");
    } catch (err) {
      if (!(err instanceof ConfirmCancelledError)) {
        setConfirmError(err);
      }
    }
  };

  const parts: CleanupParts = {
    settings,
    runs: runsQuery,
    mode: (
      <>
        <Controller
          control={form.control}
          name="mode"
          render={({ field }) => (
            <Segment
              label="Mode"
              options={phone ? PHONE_MODES : MODES}
              value={field.value}
              fill={phone}
              onChange={(next) => {
                if (next === "delete" && field.value !== "delete") {
                  // Fire-and-forget is safe: chooseDelete catches every failure and shows it.
                  void chooseDelete(field.onChange);
                  return;
                }
                if (next !== "delete") {
                  confirmedOver.current = null;
                }
                field.onChange(next);
              }}
            />
          )}
        />
        <ModeNotes mode={mode} error={errors.mode?.message} confirmError={confirmError} />
      </>
    ),
    timeInput: (
      <Input
        inputMode="numeric"
        placeholder="05:00"
        className="h-11 w-24 font-mono lg:h-auto"
        aria-label="Run time, server time"
        {...form.register("scheduleTime")}
      />
    ),
    marginInput: (
      <Input
        className="h-11 w-18 lg:h-auto"
        inputMode="numeric"
        aria-label="Hours to wait after the last watch"
        {...form.register("marginHours")}
      />
    ),
    accounts: <AccountsPicker control={form.control} accounts={knownAccounts} phone={phone} />,
    ticked: accountIds.length,
    known: knownAccounts.length,
    quorumRule: (
      <Controller
        control={form.control}
        name="quorumRule"
        render={({ field }) => (
          <Segment
            label="How many"
            options={QUORUM_RULES}
            value={field.value}
            fill={phone}
            onChange={field.onChange}
          />
        )}
      />
    ),
    ruleCaption: QUORUM_RULE_CAPTIONS[quorumRule],
    quorumBox: (
      <QuorumBox
        quorum={quorum}
        ticked={accountIds.length}
        margin={marginHours}
        rule={quorumRule}
      />
    ),
    timeError: fieldError(errors.scheduleTime?.message),
    marginError: fieldError(errors.marginHours?.message),
  };
  const handleSubmit = (event: React.SubmitEvent<HTMLFormElement>) => {
    // Fire-and-forget is safe: submit catches every failure and shows it in the save bar,
    // or under Mode for a refused Delete watched.
    void cleanupForm.submit(event);
  };

  return (
    <form onSubmit={handleSubmit} className="flex flex-col gap-4">
      {phone ? <PhoneCleanup parts={parts} /> : <DesktopCleanup parts={parts} />}
      {footer}
      <SaveBar
        isDirty={cleanupForm.isDirty}
        isSaving={cleanupForm.isSaving}
        error={cleanupForm.saveError}
        onDiscard={edit.discard}
      />
      {dialog}
    </form>
  );
}

const SUMMARY_MODE = {
  off: "Off",
  report: "Report only",
  delete: "Delete watched",
} as const satisfies Record<CleanupMode, string>;

function runsSummary(settings: CleanupSettingsView): string {
  return `${cadenceLead(settings)} ${settings.schedule_time} · ${formatCount(settings.margin_hours)} h after the last watch`;
}

function countsSummary(settings: CleanupSettingsView): string {
  const names = settings.watch_accounts
    .map((account) => account.name)
    .sort((a, b) => a.localeCompare(b));
  return names.length === 0
    ? "No account counts yet"
    : `${formatCount(settings.watch_quorum)} of ${formatList(names)} must have watched`;
}

function CleanupSummary({
  settings,
  runs,
  report,
}: {
  settings: CleanupSettingsView;
  runs: Runs;
  report: RunReport;
}) {
  const mode = cleanupMode(settings);
  return (
    <>
      <SummaryRow label="Mode">
        {mode === "delete" ? (
          <StatusChip
            status={factChip("failed", SUMMARY_MODE.delete)}
            variant="line"
            className="text-body"
          />
        ) : (
          <span className="text-body">{SUMMARY_MODE[mode]}</span>
        )}
      </SummaryRow>
      <SummaryRow label="Runs">
        <span className="text-body">{runsSummary(settings)}</span>
      </SummaryRow>
      <SummaryRow label="Counts">
        <span className="text-body">{countsSummary(settings)}</span>
      </SummaryRow>
      <SummaryLastRun runs={runs} report={report} />
    </>
  );
}

/**
 * Settings › Library's watched-media cleanup from `lg`: its policy and last run
 * as four summary lines; Edit opens the form, its warning and Run report now in
 * place under them.
 */
export function CleanupCard() {
  const queries = useCleanupQueries();
  const runReport = useRunReport();
  const pane = useEditPane("cleanup");
  const edit = useCleanupEdit(queries, pane.close);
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
          <CleanupSummary settings={settings} runs={queries.runs} report={runReport} />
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
          ) : null}
        </div>
      )}
      {discardDialog}
    </SettingsGroup>
  );
}

/** Settings › Library's watched-media cleanup below `lg`: one row pushing the cleanup's page. */
export function CleanupSummaryRow() {
  const settings = useCleanupQueries().settings.data;
  const mode = settings === undefined ? null : cleanupMode(settings);
  return (
    <SettingsGroup anchor="cleanup" title="Watched-media cleanup" drawn>
      <div className={SETTINGS_CARD}>
        <SettingsRow
          leading={<RowTile icon={Eye} />}
          title={mode === null ? "Watched-media cleanup" : SUMMARY_MODE[mode]}
          detail={
            settings === undefined ? "Deletes what your household watched" : phoneLine(settings)
          }
          to={`${LIBRARY_PATH}/cleanup`}
        />
      </div>
    </SettingsGroup>
  );
}

function phoneLine(settings: CleanupSettingsView): string {
  const when = `${cadenceDay(settings)} ${settings.schedule_time}`;
  const accounts = settings.watch_accounts.length;
  return accounts === 0
    ? when
    : `${when} · ${formatCount(settings.watch_quorum)} of ${formatCountOf(accounts, { one: "account", many: "accounts" })}`;
}

/** The phone's Cleanup page, pushed from Settings › Library; from `lg` the group is on Library. */
export function CleanupPage() {
  const layout = useLayout();
  const queries = useCleanupQueries();
  const edit = useCleanupEdit(queries);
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
