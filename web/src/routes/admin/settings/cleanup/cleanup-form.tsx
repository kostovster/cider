import { useState, type ReactNode } from "react";
import { Controller, useWatch } from "react-hook-form";
import { TriangleAlert } from "lucide-react";

import type { CleanupAccount, CleanupSettingsView } from "@/lib/api";
import { formatCount, formatCountOf } from "@/lib/format";
import { cleanupMode, type CleanupMode } from "@/lib/cleanup";
import { cn } from "@/lib/utils";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { RowError } from "@/components/primitives/row-error";
import { Segment } from "@/components/primitives/segment";
import { SaveBar } from "@/components/blocks/save-bar";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import type { Runs } from "@/routes/admin/settings/cleanup/cleanup-queries";
import {
  MODE_LABELS,
  cadenceLead,
  cadenceWord,
  lastRunFinding,
  quorumOf,
} from "@/routes/admin/settings/cleanup/cleanup-words";
import { PhoneLastRun } from "@/routes/admin/settings/cleanup/last-run";
import type { CleanupEdit, FormControl } from "@/routes/admin/settings/cleanup/useCleanupForm";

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

/** The cleanup's fields over their save bar, as the desktop pane's rows or the phone page's groups. */
export function CleanupForm({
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
