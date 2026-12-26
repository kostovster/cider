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

import {
  api,
  errorMessage,
  isLocalNetworkRefusal,
  type ProbeResult as ProbeAnswer,
} from "@/lib/api";
import { asksForHome, refusedAtHome, runProbe, type ProbeResult } from "@/lib/normalizeProbe";
import { useConnectionsChanged } from "@/hooks/useConnectionsChanged";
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
  listKey: QueryKey;
  // Where the server gives no message.
  saveFailed: (stored: T | undefined) => string;
  // As last read; a held record missing from it is dropped, edits and all.
  listed?: readonly T[] | undefined;
  // A dialog always edits its one record.
  idle?: EditorTarget<T, N> | null;
  onClosed?: () => void;
  onSwitch?: () => void;
  // Runs before any discard prompt.
  onCloseAsked?: () => void;
  // Whether the caller shows this refused save itself, so `error` stays empty.
  showsRefusal?: (error: unknown) => boolean;
}

export interface PaneEditor<V extends FieldValues, T extends Stored, N> {
  readonly form: ReturnType<typeof useForm<V>>;
  readonly target: EditorTarget<T, N> | null;
  /** Opens `next`, first asking before it drops the open one's unsaved edits. */
  readonly open: (next: EditorTarget<T, N>) => void;
  /** Closes, asking first while the form is dirty. */
  readonly requestClose: () => void;
  /** Drops what was typed; a dialog that stays mounted calls it once it is off the screen. */
  readonly startAnew: () => void;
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
    // eslint-disable-next-line @typescript-eslint/consistent-type-assertions -- every V is its own DefaultValues, which TypeScript cannot see while V is open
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
    // A dialog closes with what it showed, and starts anew once it is off the screen.
    if (next !== null || idle === null) {
      switchTo(next);
    }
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
      pending.current = null;
      close();
    }
  };

  const requestClose = () => {
    if (saving) {
      return;
    }
    options.onCloseAsked?.();
    pending.current = null;
    guard.requestClose();
  };
  const dismissing =
    <E extends Event>(dismiss: (event: E) => void) =>
    (event: E) => {
      options.onCloseAsked?.();
      dismiss(event);
    };

  return {
    form,
    target,
    open: (next) => {
      if (saving) {
        return;
      }
      options.onCloseAsked?.();
      pending.current = next;
      guard.requestClose();
    },
    requestClose,
    startAnew: () => switchTo(null),
    isOpen: (id) => stored?.id === id,
    saving,
    error,
    handleSave,
    discardDialog: guard.discardDialog,
    dialogContentProps: saving
      ? {}
      : {
          onEscapeKeyDown: dismissing(guard.contentProps.onEscapeKeyDown),
          onInteractOutside: dismissing(guard.contentProps.onInteractOutside),
        },
  };
}

interface ConnectionEditorOptions<V extends FieldValues, T extends Stored, N> extends Omit<
  PaneEditorOptions<V, T, N>,
  "onSwitch" | "onCloseAsked" | "showsRefusal" | "create"
> {
  create: (values: V) => Promise<T>;
  probeNew: (values: V) => Promise<ProbeAnswer>;
  probeStored: (stored: T) => Promise<ProbeAnswer>;
  probeChanged: (values: V, stored: T) => Promise<ProbeAnswer>;
  // One for each record the save added.
  firstTests: (created: T) => readonly FirstTest[];
}

interface FirstTest {
  readonly run: () => Promise<ProbeAnswer>;
  // Whether cider finds that health by itself within seconds.
  readonly readsItself: boolean;
}

/** The first Test of a new indexer. */
export function indexerFirstTest(id: number): FirstTest {
  return { run: () => api.testIndexer(id), readsItself: false };
}

/** The first Test of a new download client. */
export function downloadClientFirstTest(id: number): FirstTest {
  return { run: () => api.testDownloadClient(id), readsItself: true };
}

export interface ConnectionEditor<V extends FieldValues, T extends Stored, N> extends PaneEditor<
  V,
  T,
  N
> {
  readonly testing: boolean;
  /** Whether the Test running is the one a new connection takes before it is added. */
  readonly adding: boolean;
  /** What the last Test, or a save refused for the home network, says of the values as they stand. */
  readonly verdict: ProbeResult | null;
  readonly handleTest: () => Promise<void>;
  /** Runs what the home network's refusal stopped, the Test or the save, once it is allowed. */
  readonly handleAllowed: () => Promise<void>;
  /** Adds a new connection whose Test failed; `null` while there is no such verdict. */
  readonly handleAddAnyway: (() => Promise<void>) | null;
}

type Asked = "test" | "save";

interface Verdict {
  readonly result: ProbeResult;
  readonly asked: Asked;
}

interface TestRun {
  readonly id: number;
  readonly asked: Asked;
}

// A source its site slows down did answer.
function answered(result: ProbeResult | undefined): boolean {
  return result !== undefined && (result.ok || result.cause === "slowed");
}

/**
 * The indexer and download-client editors: a pane editor with Test, which probes
 * what Save would send. A verdict, or a save refused for the home network, speaks
 * for the values it met, so an edit, a switch or a newer Test drops it. A new
 * connection that did not pass a Test is tested before it is added; a failure
 * adds nothing until the operator adds it anyway.
 */
export function useConnectionEditor<V extends FieldValues, T extends Stored, N>(
  options: ConnectionEditorOptions<V, T, N>,
): ConnectionEditor<V, T, N> {
  const connectionsChanged = useConnectionsChanged();
  // The run in flight, so a probe the editor has since closed on cannot hold
  // "Testing…" up in the next one.
  const [testingRun, setTestingRun] = useState<TestRun | null>(null);
  const [verdict, setVerdict] = useState<Verdict | null>(null);
  const probeRun = useRef(0);
  const dropRun = () => {
    probeRun.current += 1;
    setTestingRun(null);
  };

  // runProbe and connectionsChanged never reject: a failure shows on the listed row.
  const testCreated = async (tests: readonly FirstTest[]) => {
    await Promise.all(tests.map((test) => runProbe(test.run)));
    void connectionsChanged();
  };
  // Whether the values being added passed their Test, as the add that began it found.
  const passed = useRef(false);
  const create = async (values: V) => {
    const tests = options.firstTests(await options.create(values));
    if (passed.current) {
      await testCreated(tests.filter((test) => !test.readsItself));
    } else {
      // Runs on after the save; a failed Test shows on the record's row.
      void testCreated(tests);
    }
  };

  const pane = usePaneEditor<V, T, N>({
    ...options,
    create,
    update: async (values, stored) => {
      await options.update(values, stored);
      // Never rejects, and the save does not wait for it.
      void connectionsChanged();
    },
    showsRefusal: (err) => {
      if (!isLocalNetworkRefusal(err)) {
        return false;
      }
      setVerdict({ result: refusedAtHome(err), asked: "save" });
      return true;
    },
    onSwitch: () => {
      dropRun();
      setVerdict(null);
    },
    // Else its answer would add the connection while the prompt is open.
    onCloseAsked: dropRun,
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
  // What the values as they stand were found to be; none for invalid values, or
  // ones the operator changed or closed on meanwhile.
  const probe = async (asked: Asked): Promise<ProbeResult | undefined> => {
    // Validated the way Save validates: a failed Test focuses the first invalid
    // field and re-checks it as the user types.
    const checked: { values?: V } = {};
    await form.handleSubmit((values) => {
      checked.values = values;
    })();
    const { values } = checked;
    if (values === undefined) {
      return undefined;
    }
    const asStored = stored !== undefined && !form.formState.isDirty;
    probeRun.current += 1;
    const id = probeRun.current;
    setTestingRun({ id, asked });
    setVerdict(null);
    const result = await runProbe(() =>
      stored === undefined
        ? options.probeNew(values)
        : asStored
          ? options.probeStored(stored)
          : options.probeChanged(values, stored),
    );
    const stands = id === probeRun.current;
    if (stands) {
      setVerdict({ result, asked });
    }
    setTestingRun((current) => (current?.id === id ? null : current));
    if (asStored) {
      // Never rejects, and the verdict does not wait for it.
      void connectionsChanged();
    }
    return stands ? result : undefined;
  };

  const save = (event?: SubmitEvent<HTMLFormElement>) => {
    if (asksForHome(verdict?.result)) {
      setVerdict(null);
    }
    return pane.handleSave(event);
  };
  const add = async (event?: SubmitEvent<HTMLFormElement>) => {
    event?.preventDefault();
    passed.current = answered(verdict?.result) || answered(await probe("save"));
    if (passed.current) {
      await pane.handleSave();
    }
  };
  const addAnyway = () => {
    passed.current = false;
    return pane.handleSave();
  };

  const handleTest = async () => {
    await probe("test");
  };
  const handleSave = stored === undefined ? add : save;
  const failed = verdict !== null && !answered(verdict.result) && !asksForHome(verdict.result);

  return {
    ...pane,
    testing: testingRun !== null,
    adding: testingRun?.asked === "save",
    verdict: verdict?.result ?? null,
    handleTest,
    handleSave,
    handleAllowed: () => (verdict?.asked === "save" ? handleSave() : handleTest()),
    handleAddAnyway: stored === undefined && failed ? addAnyway : null,
  };
}

/** What an editor's submit button reads: `add` for a new connection, and what an add is doing. */
export function submitWord(
  editor: {
    readonly target: { readonly stored?: unknown } | null;
    readonly adding: boolean;
    readonly saving: boolean;
  },
  add: string,
): string {
  if (editor.target?.stored !== undefined) {
    return "Save";
  }
  return editor.adding ? "Testing…" : editor.saving ? "Adding…" : add;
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
