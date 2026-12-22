import {
  useEffect,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
  type SubmitEvent,
} from "react";
import { useForm, type DefaultValues, type FieldValues, type Resolver } from "react-hook-form";
import { useQueryClient, type QueryKey } from "@tanstack/react-query";

import { errorMessage, isLocalNetworkRefusal, type ProbeResult as ProbeAnswer } from "@/lib/api";
import { asksForHome, refusedAtHome, runProbe, type ProbeResult } from "@/lib/normalizeProbe";
import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import type { GuardId } from "@/components/primitives/unsaved-changes";

/** What an editor holds open: a stored record, or a new one started from `seed`. */
export type EditorTarget<T, N> =
  { readonly stored: T; readonly seed?: never } | { readonly stored?: never; readonly seed: N };

interface Stored {
  readonly id: number;
}

interface PaneEditorOptions<V extends FieldValues, T extends Stored, N> {
  resolver: Resolver<V>;
  defaults: (target: EditorTarget<T, N> | null) => V;
  guardId: (target: EditorTarget<T, N> | null) => GuardId;
  guardLabel: (target: EditorTarget<T, N> | null) => string;
  create: (values: V) => Promise<unknown>;
  update: (values: V, stored: T) => Promise<unknown>;
  /** The list a save changes. */
  listKey: QueryKey;
  /** A refused save's message when the server gives none. */
  saveFailed: (stored: T | undefined) => string;
  /** The stored list as last read; a held record missing from it is dropped, edits and all. */
  listed?: readonly T[] | undefined;
  /** The target an idle editor holds: a dialog always edits its one record. */
  idle?: EditorTarget<T, N> | null;
  onSaved?: () => void;
  onClosed?: () => void;
  /** Runs whenever the editor switches to another target or closes. */
  onSwitch?: () => void;
  /** Whether the caller shows this refused save itself, so `error` stays empty. */
  showsRefusal?: (error: unknown) => boolean;
}

export interface PaneEditor<V extends FieldValues, T extends Stored, N> {
  readonly form: ReturnType<typeof useForm<V>>;
  readonly target: EditorTarget<T, N> | null;
  /** Opens `next`, first asking before it drops the open one's unsaved edits. */
  readonly open: (next: EditorTarget<T, N>) => void;
  /** Closes, asking first while the form is dirty. */
  readonly requestClose: () => void;
  readonly isOpen: (id: number) => boolean;
  readonly saving: boolean;
  /** A refused save's message. */
  readonly error: string | null;
  readonly handleSave: (event?: SubmitEvent<HTMLFormElement>) => Promise<void>;
  /** The discard prompt; render it beside the editor. */
  readonly discardDialog: ReactNode;
  /** For a dialog's content: the guard's dismissal props, none while a save is in flight. */
  readonly dialogContentProps: Partial<ReturnType<typeof useGuardedClose>["contentProps"]>;
}

/**
 * One form for the record an in-place pane or dialog holds, under one unsaved-
 * changes guard: opening another record or closing asks first while it is
 * dirty, a save in flight holds it open, and a save closes it. A held record
 * that leaves `listed` is dropped without asking.
 */
export function usePaneEditor<V extends FieldValues, T extends Stored, N>(
  options: PaneEditorOptions<V, T, N>,
): PaneEditor<V, T, N> {
  const idle = options.idle ?? null;
  const queryClient = useQueryClient();
  const [target, setTarget] = useState<EditorTarget<T, N> | null>(idle);
  const [error, setError] = useState<string | null>(null);
  const pending = useRef<EditorTarget<T, N> | null>(null);
  const form = useForm<V>({
    resolver: options.resolver,
    defaultValues: options.defaults(idle) as DefaultValues<V>,
  });

  const switchTo = (next: EditorTarget<T, N> | null) => {
    options.onSwitch?.();
    setError(null);
    form.reset(options.defaults(next ?? idle));
    setTarget(next ?? idle);
  };
  const close = () => {
    const next = pending.current;
    pending.current = null;
    switchTo(next);
    if (next === null) {
      options.onClosed?.();
    }
  };
  const guard = useGuardedClose({
    isDirty: form.formState.isDirty,
    onClose: close,
    guardId: options.guardId(target),
    guardLabel: options.guardLabel(target),
  });

  const saving = form.formState.isSubmitting;
  const stored = target?.stored;
  const { listed } = options;
  const dropped =
    stored !== undefined && listed !== undefined && !listed.some((item) => item.id === stored.id)
      ? stored.id
      : null;
  // The drop closes through `close` like every other close; the effect below
  // reads it through a ref so it reruns only when another record drops out.
  const latestClose = useRef(close);
  useEffect(() => {
    latestClose.current = close;
  });
  useEffect(() => {
    if (dropped === null) {
      return;
    }
    pending.current = null;
    latestClose.current();
  }, [dropped]);

  const save = async (values: V): Promise<boolean> => {
    setError(null);
    try {
      await (stored === undefined ? options.create(values) : options.update(values, stored));
      return true;
    } catch (err) {
      if (!options.showsRefusal?.(err)) {
        setError(errorMessage(err, options.saveFailed(stored)));
      }
      return false;
    }
  };

  const handleSave = async (event?: SubmitEvent<HTMLFormElement>) => {
    const outcome = { saved: false };
    await form.handleSubmit(async (values) => {
      outcome.saved = await save(values);
    })(event);
    // handleSubmit marks the form submitted only after its callback returns,
    // so closing inside the callback would reopen the editor already submitted.
    if (outcome.saved) {
      // invalidateQueries never rejects; a failed refetch shows in the list's own error state.
      void queryClient.invalidateQueries({ queryKey: options.listKey });
      options.onSaved?.();
      pending.current = null;
      close();
    }
  };

  const requestClose = () => {
    if (saving) {
      return;
    }
    pending.current = null;
    guard.requestClose();
  };

  return {
    form,
    target,
    open: (next) => {
      if (saving) {
        return;
      }
      pending.current = next;
      guard.requestClose();
    },
    requestClose,
    isOpen: (id) => stored?.id === id,
    saving,
    error,
    handleSave,
    discardDialog: guard.discardDialog,
    dialogContentProps: saving ? {} : guard.contentProps,
  };
}

interface ConnectionEditorOptions<V extends FieldValues, T extends Stored, N> extends Omit<
  PaneEditorOptions<V, T, N>,
  "onSwitch"
> {
  probeNew: (values: V) => Promise<ProbeAnswer>;
  probeStored: (stored: T) => Promise<ProbeAnswer>;
  probeChanged: (values: V, stored: T) => Promise<ProbeAnswer>;
}

export interface ConnectionEditor<V extends FieldValues, T extends Stored, N> extends PaneEditor<
  V,
  T,
  N
> {
  readonly testing: boolean;
  /** What the last Test, or a save refused for the home network, says of the values as they stand. */
  readonly verdict: ProbeResult | null;
  readonly handleTest: () => Promise<void>;
  /** Runs what the home network's refusal stopped, the Test or the save, once it is allowed. */
  readonly handleAllowed: () => Promise<void>;
}

interface Verdict {
  readonly result: ProbeResult;
  readonly asked: "test" | "save";
}

/**
 * The indexer and download-client editors: a pane editor with Test. Test
 * probes exactly what Save would send (a stored connection with no edits as
 * saved, which records its health); a verdict speaks for the values it tested,
 * so an edit, a switch or a newer Test drops it. A save refused because the
 * address is on the home network reads as a verdict too.
 */
export function useConnectionEditor<V extends FieldValues, T extends Stored, N>(
  options: ConnectionEditorOptions<V, T, N>,
): ConnectionEditor<V, T, N> {
  const queryClient = useQueryClient();
  // The run in flight, so a probe the editor has since closed on cannot hold
  // "Testing…" up in the next one.
  const [testingRun, setTestingRun] = useState<number | null>(null);
  const [verdict, setVerdict] = useState<Verdict | null>(null);
  const probeRun = useRef(0);
  const pane = usePaneEditor<V, T, N>({
    ...options,
    showsRefusal: (err) => {
      if (!isLocalNetworkRefusal(err)) {
        return false;
      }
      setVerdict({ result: refusedAtHome(err), asked: "save" });
      return true;
    },
    onSwitch: () => {
      probeRun.current += 1;
      setTestingRun(null);
      setVerdict(null);
    },
  });
  const { form } = pane;

  useEffect(
    () =>
      form.subscribe({
        formState: { values: true },
        callback: () => {
          probeRun.current += 1;
          setVerdict(null);
        },
      }),
    [form],
  );

  const stored = pane.target?.stored;
  const handleTest = async () => {
    // Validated the way Save validates: a failed Test focuses the first invalid
    // field and re-checks it as the user types.
    const checked: { values?: V } = {};
    await form.handleSubmit((values) => {
      checked.values = values;
    })();
    const { values } = checked;
    if (values === undefined) {
      return;
    }
    const asStored = stored !== undefined && !form.formState.isDirty;
    probeRun.current += 1;
    const run = probeRun.current;
    setTestingRun(run);
    setVerdict(null);
    const result = await runProbe(() =>
      stored === undefined
        ? options.probeNew(values)
        : asStored
          ? options.probeStored(stored)
          : options.probeChanged(values, stored),
    );
    if (run === probeRun.current) {
      setVerdict({ result, asked: "test" });
    }
    setTestingRun((current) => (current === run ? null : current));
    if (asStored) {
      // invalidateQueries never rejects; a failed refetch shows in the list's own error state.
      void queryClient.invalidateQueries({ queryKey: options.listKey });
    }
  };

  const handleSave = (event?: SubmitEvent<HTMLFormElement>) => {
    if (asksForHome(verdict?.result)) {
      setVerdict(null);
    }
    return pane.handleSave(event);
  };

  return {
    ...pane,
    testing: testingRun !== null,
    verdict: verdict?.result ?? null,
    handleTest,
    handleSave,
    handleAllowed: () => (verdict?.asked === "save" ? handleSave() : handleTest()),
  };
}

/**
 * Hands focus to `target` once a pane that held it closes, so it does not fall
 * back to the page; focus the operator moved elsewhere stays where it is.
 */
export function useFocusOnClose(open: boolean, target: RefObject<HTMLElement | null>): void {
  const wasOpen = useRef(open);
  useEffect(() => {
    if (wasOpen.current && !open) {
      const active = document.activeElement;
      if (active === null || active === document.body) {
        target.current?.focus();
      }
    }
    wasOpen.current = open;
  }, [open, target]);
}
