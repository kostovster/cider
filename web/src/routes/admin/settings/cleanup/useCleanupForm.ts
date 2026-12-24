import { useMemo, useRef } from "react";
import { useQueryClient } from "@tanstack/react-query";
import type { Control } from "react-hook-form";
import { z } from "zod";

import { api, type CleanupAccount, type CleanupSettingsView } from "@/lib/api";
import { cleanupMode, type CleanupMode } from "@/lib/cleanup";
import { queryKeys } from "@/lib/queryKeys";
import { useSettingsForm } from "@/hooks/useSettingsForm";
import type { CleanupQueries } from "@/routes/admin/settings/cleanup/cleanup-queries";
import { MODE_LABELS } from "@/routes/admin/settings/cleanup/cleanup-words";

const schema = z.object({
  mode: z.enum(["off", "report", "delete"]),
  scheduleTime: z.string().regex(/^([01]\d|2[0-3]):[0-5]\d$/, "Use HH:MM (24-hour)"),
  marginHours: z.string().regex(/^[1-9]\d*$/, "At least 1 hour"),
  accountIds: z.array(z.string()),
  quorumRule: z.enum(["half", "any_two"]),
});

export type FormValues = z.input<typeof schema>;

// Thrown when the stored mode is not the one the Delete watched confirm was given over.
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

interface ModeChoice {
  // The stored mode the confirm speaks of.
  stored: CleanupMode;
  select: (mode: CleanupMode) => void;
  // Asks before Delete watched is chosen; a rejection keeps the mode.
  confirmDelete: () => Promise<void>;
}

/**
 * The cleanup policy's form. A save turns deleting on only over the stored mode that choosing
 * Delete watched was confirmed for; another mode, a save and a discard take that confirm back.
 */
export function useCleanupForm(queries: CleanupQueries, afterSave: () => void = () => undefined) {
  const queryClient = useQueryClient();
  const knownAccounts = useKnownAccounts(queries);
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
  const chooseMode = async (next: CleanupMode, { stored, select, confirmDelete }: ModeChoice) => {
    if (next !== "delete") {
      confirmedOver.current = null;
    } else if (cleanupForm.form.getValues("mode") !== "delete") {
      await confirmDelete();
      confirmedOver.current = stored;
    }
    select(next);
  };
  const discard = () => {
    confirmedOver.current = null;
    cleanupForm.discard();
  };
  return { queries, knownAccounts, cleanupForm, chooseMode, discard };
}

export type CleanupEdit = ReturnType<typeof useCleanupForm>;

export type FormControl = Control<FormValues, unknown, z.output<typeof schema>>;
