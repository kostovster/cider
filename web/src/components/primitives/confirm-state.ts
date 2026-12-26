import { useCallback, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { LucideIcon } from "lucide-react";

import { errorMessage } from "@/lib/api";

interface ConfirmBase {
  title: React.ReactNode;
  description?: React.ReactNode;
  confirmLabel?: string;
  /**
   * The element to focus once the dialog closes, for a confirm opened from a
   * menu whose item has unmounted by then. `confirmed` is false after a cancel
   * or a Close, so a confirm that removes its own row can pick a fallback.
   */
  returnFocus?: (confirmed: boolean) => HTMLElement | null | undefined;
}

// Each kind of confirm refuses the other's options by name: it would leave one undrawn without a
// word, and TypeScript alone lets one through that is spread in.
type No<Options> = Partial<Record<keyof Options, never>>;

interface PlainOptions {
  /** Stands in a red badge beside the title, on a wider dialog. */
  icon?: LucideIcon;
  /**
   * The confirm button's colour: red by default, for what deletes or stops
   * something; `primary` blue for what gets something.
   */
  tone?: "primary";
  cancelLabel?: string;
  /** The rebuilt screens' layout: 44 px buttons below `lg`, the title clear of the close button. */
  drawn?: boolean;
}

interface DeleteOptions {
  deleteShape: "title" | "file";
  /** Leads the confirm button's label. */
  confirmIcon?: LucideIcon;
  /** `checked` is how it stands as the dialog opens. */
  checkbox: { label: React.ReactNode; checked: boolean };
  /** A second choice of its own, unticked at first. */
  extraCheckbox?: { label: React.ReactNode; detail: React.ReactNode };
  /**
   * A checkbox above the two others that decides for them: ticked, it ticks and
   * locks both and names the confirm button; unticked, both hold what they held.
   */
  takeover?: { label: React.ReactNode; detail: React.ReactNode; confirmLabel: string } | undefined;
}

/** A question with nothing to choose but Confirm and Cancel. */
export interface PlainConfirm extends ConfirmBase, PlainOptions, No<DeleteOptions> {
  /**
   * Runs on confirm, with the dialog open and the confirm button pending. It
   * resolving closes the dialog; it resolving to another question asks that one
   * in turn, Cancel taking focus; it rejecting keeps the dialog open with the
   * error's message (an `ApiError`'s verbatim, otherwise a generic one), confirm
   * disabled and Cancel as Close, which takes focus.
   */
  // eslint-disable-next-line @typescript-eslint/no-invalid-void-type -- most actions answer nothing, and a Promise<void> does not fit a union with undefined
  action?: () => Promise<PlainConfirm | void>;
}

/** How the checkboxes of a delete stood as it was confirmed. */
export interface DeleteChoices {
  checkbox: boolean;
  extraCheckbox: boolean;
  takeover: boolean;
}

/** The delete dialog of a whole title or of one file, a bottom sheet on the phone. */
export interface DeleteConfirm extends ConfirmBase, DeleteOptions, No<PlainOptions> {
  /** Runs, closes and fails as a plain confirm's does, but never asks again. */
  action: (choices: DeleteChoices) => Promise<void>;
}

export type ConfirmOptions = PlainConfirm | DeleteConfirm;

/**
 * A plain confirm whose options need an async lookup. The dialog opens on `title`,
 * in the loader's own `tone` and `drawn` layout, with Confirm disabled while `load`
 * runs; Cancel works throughout. A failed load closes the dialog and rejects
 * `confirm()` with the load's error; `returnFocus` applies to both ends.
 */
export interface ConfirmLoader
  extends Pick<PlainConfirm, "title" | "tone" | "drawn" | "returnFocus">, No<DeleteOptions> {
  load: () => Promise<PlainConfirm>;
}

export type ConfirmRequest = ConfirmOptions | ConfirmLoader;

// How one confirm ends, called once. It also tells which confirm is current: a loader or an
// action that settles late checks it.
interface PendingConfirm {
  confirmed: () => void;
  cancelled: () => void;
  failed: (error: unknown) => void;
}

type Phase =
  | { kind: "loading"; options: ConfirmLoader }
  | { kind: "ready"; options: ConfirmOptions }
  | { kind: "running"; options: ConfirmOptions }
  | { kind: "failed"; options: ConfirmOptions; message: string };

/**
 * What one confirm goes through, from its question to its answer; it draws nothing. `accept`
 * runs the action it is given, the one of the question on screen.
 */
export function useConfirmState() {
  // Closing changes `open` alone: the dialog is on screen until its closing animation ends.
  const [shown, setShown] = useState<{ phase: Phase; open: boolean } | null>(null);
  // A number for each question, so what is drawn for one keeps nothing of the one before.
  const [asked, setAsked] = useState(0);
  // Set together with the phase: a loader or an action can settle before the
  // next render, and must see which confirm is current.
  const pendingRef = useRef<PendingConfirm | null>(null);
  const returnFocusRef = useRef<HTMLElement | null>(null);
  const cancelButtonRef = useRef<HTMLButtonElement>(null);

  const show = useCallback((phase: Phase) => setShown({ phase, open: true }), []);

  const ready = useCallback(
    (options: ConfirmOptions) => {
      show({ kind: "ready", options });
      setAsked((count) => count + 1);
    },
    [show],
  );

  const close = useCallback((focusAfter?: HTMLElement | null) => {
    pendingRef.current = null;
    returnFocusRef.current = focusAfter ?? null;
    setShown((last) => last && { ...last, open: false });
  }, []);

  const ask = useCallback(
    (request: ConfirmRequest, pending: PendingConfirm) => {
      pendingRef.current = pending;
      if (!("load" in request)) {
        ready(request);
        return;
      }
      show({ kind: "loading", options: request });
      // A loader that throws before returning its promise fails like one that rejects.
      Promise.resolve()
        .then(() => request.load())
        .then(
          (options) => {
            if (pendingRef.current === pending) {
              ready(options);
            }
          },
          (error: unknown) => {
            if (pendingRef.current === pending) {
              close(request.returnFocus?.(false));
              pending.failed(error);
            }
          },
        );
    },
    [show, ready, close],
  );

  const cancel = () => {
    const current = pendingRef.current;
    if (!current || shown === null || shown.phase.kind === "running") {
      return;
    }
    close(shown.phase.options.returnFocus?.(false));
    current.cancelled();
  };

  const accept = async (action: PlainConfirm["action"]) => {
    const current = pendingRef.current;
    if (!current || shown?.phase.kind !== "ready") {
      return;
    }
    const { options } = shown.phase;
    if (action) {
      show({ kind: "running", options });
      let next: PlainConfirm | undefined;
      try {
        next = (await action()) ?? undefined;
      } catch (error) {
        if (pendingRef.current !== current) {
          current.failed(error);
          return;
        }
        // Commit first: Close is disabled until the failed phase renders.
        flushSync(() => {
          show({
            kind: "failed",
            options,
            message: errorMessage(error, "Something went wrong."),
          });
        });
        cancelButtonRef.current?.focus();
        return;
      }
      if (next !== undefined) {
        const question = next;
        if (pendingRef.current !== current) {
          current.cancelled();
          return;
        }
        // Off the confirm button, whose repeated key press would answer a question not yet read.
        flushSync(() => ready(question));
        cancelButtonRef.current?.focus();
        return;
      }
    }
    if (pendingRef.current === current) {
      close(options.returnFocus?.(true));
    }
    current.confirmed();
  };

  const handleCloseAutoFocus = (event: Event) => {
    const target = returnFocusRef.current;
    returnFocusRef.current = null;
    if (target) {
      event.preventDefault();
      target.focus();
    }
  };

  return {
    shown,
    asked,
    ask,
    cancel,
    accept,
    cancelButtonRef,
    handleCloseAutoFocus,
  };
}

export type ConfirmState = ReturnType<typeof useConfirmState>;
