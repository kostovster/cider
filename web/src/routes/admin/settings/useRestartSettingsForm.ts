import type { SubmitEvent } from "react";

import {
  useSettingsForm,
  type FormSchema,
  type UseSettingsFormOptions,
} from "@/hooks/useSettingsForm";
import { useRestarting, useSaveThenRestart } from "@/components/blocks/restart-wait";

/**
 * The explicit-save settings form whose save restarts cider: `save` runs inside the restart
 * wait, `restarting` holds until cider is back, and `handleSubmit` calls `onSavingChange` with
 * `true` before the save and `false` once it settles, whatever the outcome.
 */
export function useRestartSettingsForm<S extends FormSchema, TServer, TSaved = TServer>(
  options: UseSettingsFormOptions<S, TServer, TSaved>,
  onSavingChange?: ((saving: boolean) => void) | undefined,
) {
  const restart = useSaveThenRestart();
  const restarting = useRestarting();
  const { form, isReady, isDirty, isSaving, submit, discard, saveError } = useSettingsForm<
    S,
    TServer,
    TSaved
  >({
    ...options,
    save: (values, fresh) => restart(() => options.save(values, fresh)),
  });
  const handleSubmit = async (event?: SubmitEvent<HTMLFormElement>) => {
    onSavingChange?.(true);
    try {
      await submit(event);
    } finally {
      onSavingChange?.(false);
    }
  };
  return { form, isReady, isDirty, isSaving, discard, saveError, restarting, handleSubmit };
}
