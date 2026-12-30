import { useState, type ReactNode } from "react";
import { Controller, useController, useFormState, useWatch } from "react-hook-form";
import { TriangleAlert } from "lucide-react";

import type { CleanupAccount, CleanupSettingsView } from "@/lib/api";
import { formatCount, formatCountOf } from "@/lib/format";
import { cleanupMode, type CleanupMode } from "@/lib/cleanup";
import { cn } from "@/lib/utils";
import {
  ConfirmCancelledError,
  useConfirmDialog,
  type PlainConfirm,
} from "@/components/primitives/confirm-dialog";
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
import type {
  CleanupEdit,
  FormControl,
  FormValues,
} from "@/routes/admin/settings/cleanup/useCleanupForm";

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

interface ModeFieldProps {
  // Asks before Delete watched; `select` puts the chosen mode into the field.
  onChoose: (next: CleanupMode, select: (mode: CleanupMode) => void) => void;
  confirmError: unknown;
}

function ModeField({
  control,
  phone,
  onChoose,
  confirmError,
}: ModeFieldProps & { control: FormControl; phone: boolean }) {
  const { field, fieldState } = useController({ control, name: "mode" });
  return (
    <>
      <Segment
        label="Mode"
        options={phone ? PHONE_MODES : MODES}
        value={field.value}
        fill={phone}
        onChange={(next) => onChoose(next, field.onChange)}
      />
      <div role="status">
        {field.value === "delete" ? (
          <p className="mt-2 flex items-start gap-2 text-small text-status-failed">
            <TriangleAlert className="mt-0.5 size-4 shrink-0 max-lg:hidden" aria-hidden />
            <span>Deleted files can&apos;t be recovered.</span>
          </p>
        ) : null}
      </div>
      {fieldState.error === undefined ? null : (
        <p role="alert" className="mt-2 text-small text-status-failed">
          {fieldState.error.message}
        </p>
      )}
      {confirmError === null ? null : (
        <RowError error={confirmError} fallback="Couldn't open the Delete watched confirm." />
      )}
    </>
  );
}

function TimeInput({ control }: { control: FormControl }) {
  return (
    <Input
      inputMode="numeric"
      placeholder="05:00"
      className="h-11 w-24 font-mono lg:h-auto"
      aria-label="Run time, server time"
      {...control.register("scheduleTime")}
    />
  );
}

function MarginInput({ control }: { control: FormControl }) {
  return (
    <Input
      className="h-11 w-18 lg:h-auto"
      inputMode="numeric"
      aria-label="Hours to wait after the last watch"
      {...control.register("marginHours")}
    />
  );
}

function InputError({
  control,
  name,
}: {
  control: FormControl;
  name: "scheduleTime" | "marginHours";
}) {
  const message = useFormState({ control, name }).errors[name]?.message;
  return message === undefined ? null : (
    <p role="alert" className="mt-1 text-small text-status-failed">
      {message}
    </p>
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

function RuleField({ control, phone }: { control: FormControl; phone: boolean }) {
  return (
    <Controller
      control={control}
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
  );
}

function QuorumBox({ control, settings }: { control: FormControl; settings: CleanupSettingsView }) {
  const [accountIds, margin, rule] = useWatch({
    control,
    name: ["accountIds", "marginHours", "quorumRule"],
  });
  const quorum = quorumOf(settings, accountIds, rule);
  const accounts = formatCountOf(accountIds.length, { one: "account", many: "accounts" });
  const sentence =
    accountIds.length === 0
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

/** A titled group of a phone settings page, `count` at its heading's end. */
export function PhoneGroup({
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

interface FieldsProps {
  edit: CleanupEdit;
  settings: CleanupSettingsView;
  mode: ModeFieldProps;
}

function PhoneFields({ edit, settings, mode }: FieldsProps) {
  const { control } = edit.cleanupForm.form;
  const ticked = useWatch({ control, name: "accountIds" }).length;
  return (
    <>
      <div>
        <ModeField control={control} phone {...mode} />
      </div>
      <PhoneGroup label="When">
        <div className={SETTINGS_CARD}>
          <div className="flex min-h-14 items-center justify-between gap-3 px-4 py-2.5">
            <span className="text-body-m">{cadenceLead(settings)}</span>
            <TimeInput control={control} />
          </div>
          <div className="flex min-h-14 items-center justify-between gap-3 px-4 py-2.5">
            <span className="text-body-m">Hours after the last watch</span>
            <MarginInput control={control} />
          </div>
        </div>
        <InputError control={control} name="scheduleTime" />
        <InputError control={control} name="marginHours" />
      </PhoneGroup>
      <PhoneGroup label="Accounts that count" count={`${ticked} of ${edit.knownAccounts.length}`}>
        <AccountsPicker control={control} accounts={edit.knownAccounts} phone />
      </PhoneGroup>
      <PhoneGroup label="How many">
        <RuleField control={control} phone />
        <QuorumBox control={control} settings={settings} />
      </PhoneGroup>
      <PhoneGroup label="Last run">
        <div className={cn(SETTINGS_CARD, "px-4 py-1")}>
          <PhoneLastRun runs={edit.queries.runs} />
        </div>
      </PhoneGroup>
    </>
  );
}

// Below `xl` the 200 px label column leaves the controls too little room, so the label
// sits above them.
function KvRow({
  label,
  children,
  labelOffset,
}: {
  label: string;
  children: ReactNode;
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
      <span className="max-xl:hidden" />
    </div>
  );
}

function DesktopFields({ edit, settings, mode }: FieldsProps) {
  const { control } = edit.cleanupForm.form;
  const rule = useWatch({ control, name: "quorumRule" });
  return (
    <div className="-mx-4 [&>*+*]:border-t [&>*+*]:border-border">
      <KvRow label="Mode" labelOffset="xl:pt-2">
        <ModeField control={control} phone={false} {...mode} />
      </KvRow>
      <KvRow label="Runs">
        <div className="flex flex-wrap items-center gap-3">
          <span className="text-body">{cadenceLead(settings)}</span>
          <TimeInput control={control} />
          <span className="text-small text-muted-foreground">server time</span>
        </div>
        <InputError control={control} name="scheduleTime" />
      </KvRow>
      <KvRow label="Waits">
        <div className="flex flex-wrap items-center gap-3">
          <MarginInput control={control} />
          <span className="text-body">hours after the last watch</span>
        </div>
        <InputError control={control} name="marginHours" />
      </KvRow>
      <KvRow label="Accounts that count" labelOffset="xl:pt-3">
        <AccountsPicker control={control} accounts={edit.knownAccounts} phone={false} />
      </KvRow>
      <KvRow label="How many" labelOffset="xl:pt-2">
        <RuleField control={control} phone={false} />
        <p className="mt-2 text-small text-muted-foreground">{QUORUM_RULE_CAPTIONS[rule]}</p>
      </KvRow>
    </div>
  );
}

function deleteTitle(settings: CleanupSettingsView): string {
  return `Delete watched media ${cadenceWord(settings)}?`;
}

function deleteConfirm({
  settings,
  values: { accountIds, scheduleTime, marginHours, quorumRule },
  runs,
}: {
  settings: CleanupSettingsView;
  values: FormValues;
  runs: Runs;
}): PlainConfirm {
  const quorum = quorumOf(settings, accountIds, quorumRule);
  const ticked = formatCountOf(accountIds.length, { one: "account", many: "accounts" });
  const who = quorum === null ? "the ticked accounts" : `${formatCount(quorum)} of the ${ticked}`;
  const effect =
    accountIds.length === 0
      ? `No account is ticked, so from the next run at ${scheduleTime} cider deletes nothing until you tick the accounts whose watches count.`
      : `From the next run at ${scheduleTime}, cider deletes the files of movies and episodes that ${who} watched, ${marginHours} hours after the latest watch.`;
  const finding = runs.isSuccess ? lastRunFinding(runs.data) : "The last run could not be read.";
  return {
    title: deleteTitle(settings),
    description: (
      <>
        <span className="block text-body-m text-foreground">{effect}</span>
        <span className="mt-2 block text-small text-muted-foreground">
          {`${finding} Music is never deleted.`}
        </span>
      </>
    ),
    icon: TriangleAlert,
    confirmLabel: "Delete watched",
    drawn: true,
  };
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
  const { queries, cleanupForm } = edit;
  const { confirm, dialog } = useConfirmDialog();
  const [confirmError, setConfirmError] = useState<unknown>(null);
  const settings = queries.settings.data;

  if (queries.settings.error) {
    return <RowError error={queries.settings.error} fallback="Couldn't load the cleanup policy." />;
  }
  if (!cleanupForm.isReady || settings === undefined) {
    return <Skeleton aria-hidden className="h-64 w-full rounded-lg" />;
  }

  const confirmDelete = () => {
    setConfirmError(null);
    const values = cleanupForm.form.getValues();
    const question = (runs: Runs) => deleteConfirm({ settings, values, runs });
    const { runs } = queries;
    return confirm(
      runs.isPending
        ? {
            title: deleteTitle(settings),
            drawn: true,
            // While the first read is on its way refetch waits for it, and it never rejects.
            load: async () => question(await runs.refetch()),
          }
        : question(runs),
    );
  };
  const chooseMode = async (next: CleanupMode, select: (mode: CleanupMode) => void) => {
    try {
      await edit.chooseMode(next, { stored: cleanupMode(settings), select, confirmDelete });
    } catch (err) {
      if (!(err instanceof ConfirmCancelledError)) {
        setConfirmError(err);
      }
    }
  };
  const mode: ModeFieldProps = {
    // Fire-and-forget is safe: chooseMode catches every failure and shows it.
    onChoose: (next, select) => void chooseMode(next, select),
    confirmError,
  };
  const handleSubmit = (event: React.SubmitEvent<HTMLFormElement>) => {
    // Fire-and-forget is safe: submit catches every failure and shows it in the save bar,
    // or under Mode for a refused Delete watched.
    void cleanupForm.submit(event);
  };
  const Fields = phone ? PhoneFields : DesktopFields;

  return (
    <form onSubmit={handleSubmit} className="flex flex-col gap-4">
      <Fields edit={edit} settings={settings} mode={mode} />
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
