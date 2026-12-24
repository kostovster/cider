/**
 * The explicit-save settings form.
 * react-hook-form + zod over one section's GET, registered with the
 * unsaved-changes guard.
 *
 * The form stays unready until the GET resolves, then takes the server row as
 * its baseline. A later refetch re-baselines only while the form is clean, so
 * it never clobbers edits; a row that lands while the form is dirty becomes the
 * baseline once the form is clean again (a Discard shows it). An edit typed
 * while a save is in flight stays dirty against the saved row. A save re-reads
 * the row through the API first and hands that fresh row to `save`, so a
 * whole-row PUT echoes the server's current hidden fields rather than the copy
 * the form was seeded from.
 */
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useForm, type FieldPath, type FieldValues, type UseFormReturn } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { useQueryClient, type QueryKey, type UseQueryResult } from "@tanstack/react-query";
import type { z } from "zod";

import { useDirtyRegistration, type GuardId } from "@/components/primitives/unsaved-changes";
import { ApiError } from "@/lib/api";
import { RestartTimedOut } from "@/lib/restart";

const SAVE_FAILED = "Couldn't save changes.";

// The form reads and writes field values, so both sides of the schema are objects.
export type FormSchema = z.ZodType<FieldValues, FieldValues>;

interface BaseOptions<S extends FormSchema, TServer, TSaved> {
  guardId: GuardId;
  guardLabel: string;
  schema: S;
  query: UseQueryResult<TServer>;
  /**
   * Secret inputs ALWAYS map to "": a blank secret is omitted from the write.
   * Keep them top-level fields: an edit typed during a save carries over whole
   * top-level fields, so a secret nested beside the edited field would come back.
   */
  toValues: (server: TServer) => z.input<S>;
  save: (values: z.output<S>, fresh: TServer) => Promise<TSaved>;
  /** MUST call the API directly (`api.getX()`), never the query cache. */
  fetchFresh: () => Promise<TServer>;
  invalidate: readonly QueryKey[];
  onSaved?: (saved: TSaved) => void;
  /** Maps a save failure to field errors; `null` or no field shows it as the form's error. */
  mapServerError?: (err: unknown) => Partial<Record<FieldPath<z.input<S>>, string>> | null;
}

// `rebaseline` defaults to `toValues(saved)`, so it is required when `save` returns something else.
type RebaselineOption<S extends FormSchema, TServer, TSaved> = [TSaved] extends [TServer]
  ? { rebaseline?: (saved: TSaved) => z.input<S> }
  : { rebaseline: (saved: TSaved) => z.input<S> };

export type UseSettingsFormOptions<S extends FormSchema, TServer, TSaved = TServer> = BaseOptions<
  S,
  TServer,
  TSaved
> &
  RebaselineOption<S, TServer, TSaved>;

export interface UseSettingsFormResult<S extends FormSchema> {
  form: UseFormReturn<z.input<S>, unknown, z.output<S>>;
  isReady: boolean;
  isDirty: boolean;
  isSaving: boolean;
  submit: (e?: React.BaseSyntheticEvent) => Promise<void>;
  discard: () => void;
  saveError: string | null;
}

function serializeFields(values: FieldValues): Map<string, string> {
  return new Map(Object.entries(values).map(([name, value]) => [name, JSON.stringify(value)]));
}

function fieldsChangedSince(
  snapshot: ReadonlyMap<string, string>,
  values: FieldValues,
): FieldValues {
  return Object.fromEntries(
    Object.entries(values).filter(([name, value]) => snapshot.get(name) !== JSON.stringify(value)),
  );
}

export function useSettingsForm<S extends FormSchema, TServer, TSaved = TServer>(
  opts: UseSettingsFormOptions<S, TServer, TSaved>,
): UseSettingsFormResult<S> {
  const queryClient = useQueryClient();
  const form = useForm<z.input<S>, unknown, z.output<S>>({ resolver: zodResolver(opts.schema) });
  const [isReady, setIsReady] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const formIsDirty = form.formState.isDirty;
  const isDirty = isReady && formIsDirty;
  useDirtyRegistration(opts.guardId, opts.guardLabel, isDirty);

  const latest = useRef(opts);
  useLayoutEffect(() => {
    latest.current = opts;
  });

  // The query row the form last took as its baseline, or the row a save superseded.
  const baselineFrom = useRef<TServer | undefined>(undefined);
  const server = opts.query.data;
  useEffect(() => {
    if (server === undefined || server === baselineFrom.current) {
      return;
    }
    if (baselineFrom.current !== undefined && formIsDirty) {
      return;
    }
    form.reset(latest.current.toValues(server));
    baselineFrom.current = server;
    setIsReady(true);
  }, [server, form, formIsDirty]);

  const rebaselineFrom = (saved: TSaved): z.input<S> => {
    const { rebaseline, toValues } = latest.current;
    // eslint-disable-next-line @typescript-eslint/consistent-type-assertions -- RebaselineOption makes `rebaseline` required whenever TSaved is not a TServer
    return rebaseline ? rebaseline(saved) : toValues(saved as unknown as TServer);
  };

  const reportSaveError = (err: unknown) => {
    const fieldErrors = latest.current.mapServerError?.(err) ?? {};
    let shown = 0;
    for (const [name, message] of Object.entries<string | undefined>(fieldErrors)) {
      if (message !== undefined) {
        // eslint-disable-next-line @typescript-eslint/consistent-type-assertions -- the keys come from a record typed by FieldPath; Object.entries widens them to string
        form.setError(name as FieldPath<z.input<S>>, { message });
        shown += 1;
      }
    }
    if (shown === 0) {
      setSaveError(
        err instanceof ApiError || err instanceof RestartTimedOut ? err.message : SAVE_FAILED,
      );
    }
  };

  const submit = form.handleSubmit(async (values) => {
    const { save, fetchFresh, invalidate, onSaved } = latest.current;
    const submitted = serializeFields(form.getValues());
    setSaveError(null);
    let saved: TSaved;
    try {
      saved = await save(values, await fetchFresh());
    } catch (err) {
      reportSaveError(err);
      return;
    }
    const typedWhileSaving = fieldsChangedSince(submitted, form.getValues());
    const baseline = rebaselineFrom(saved);
    form.reset(baseline);
    baselineFrom.current = latest.current.query.data;
    if (Object.keys(typedWhileSaving).length > 0) {
      form.reset({ ...baseline, ...typedWhileSaving }, { keepDefaultValues: true });
    }
    for (const queryKey of invalidate) {
      void queryClient.invalidateQueries({ queryKey });
    }
    onSaved?.(saved);
  });

  const discard = () => {
    setSaveError(null);
    form.reset();
  };

  return {
    form,
    isReady,
    isDirty,
    isSaving: form.formState.isSubmitting,
    submit,
    discard,
    saveError,
  };
}
