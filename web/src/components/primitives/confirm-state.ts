import { useCallback, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { LucideIcon } from "lucide-react";

import { errorMessage } from "@/lib/api";

export interface ConfirmOptions {
  title: React.ReactNode;
  description?: React.ReactNode;
  /**
   * Optional lead icon. When set, the dialog renders the DS danger template — a
   * 40px circular status-failed-soft badge holding this icon beside the title,
   * on a wider 430px surface. Omitted keeps the compact 340px text-only confirm
   * every other consumer uses.
   */
  icon?: LucideIcon;
  confirmLabel?: string;
  /**
   * The confirm button's colour: red by default, for what deletes or stops
   * something; `primary` blue for what gets something.
   */
  tone?: "primary";
  cancelLabel?: string;
  /** The rebuilt screens' layout: 44 px buttons below `lg`, the title clear of the close button. */
  drawn?: boolean;
  /**
   * Draws the delete dialog of a whole title (`title`) or of one file (`file`):
   * the checkboxes as rows, and a bottom sheet on the phone.
   */
  deleteShape?: "title" | "file";
  /** Leads the confirm button's label. */
  confirmIcon?: LucideIcon;
  /** Renders an inline checkbox; its state is returned to the resolver. */
  checkboxLabel?: React.ReactNode;
  /** Initial checkbox value. Defaults to false. */
  checkboxDefault?: boolean;
  /**
   * Renders a second inline checkbox below the first; its state is returned as
   * `extraCheckbox`. Used where one destructive action carries two independent
   * choices — deleting a file from disk, and blocklisting the release it came
   * from.
   */
  extraCheckboxLabel?: React.ReactNode;
  /** A muted line under the second checkbox's label. */
  extraCheckboxDetail?: React.ReactNode;
  /**
   * Renders a checkbox above the two others that decides for them: ticked, it
   * ticks and locks both and names the confirm button; unticked, both hold what
   * they held. Its state is returned as `takeover`.
   */
  takeover?: { label: React.ReactNode; detail: React.ReactNode; confirmLabel: string } | undefined;
  /**
   * Runs on confirm, given the checkbox choices, with the dialog open and the
   * confirm button pending. It resolving closes the dialog and resolves
   * `confirm()`; it resolving to other options keeps the dialog open to ask
   * those in turn, Cancel taking focus; it rejecting keeps the dialog open with
   * the error's message (an `ApiError`'s verbatim, otherwise a generic one),
   * confirm disabled and Cancel as Close, which takes focus.
   */
  action?: (choices: ConfirmResult) => Promise<ConfirmOptions | void>;
  /**
   * The element to focus once the dialog closes, for a confirm opened from a
   * menu whose item has unmounted by then. `confirmed` is false after a cancel
   * or a Close, so a confirm that removes its own row can pick a fallback.
   */
  returnFocus?: (confirmed: boolean) => HTMLElement | null | undefined;
}

/**
 * A confirm whose options need an async lookup. The dialog opens on `title`, in
 * the loader's own `tone` and `drawn` layout, with Confirm disabled while `load`
 * runs; Cancel works throughout. A failed load closes the dialog and rejects
 * `confirm()` with the load's error; `returnFocus` applies to both ends.
 */
export interface ConfirmLoader extends Pick<
  ConfirmOptions,
  "title" | "tone" | "drawn" | "returnFocus"
> {
  load: () => Promise<ConfirmOptions>;
}

export type ConfirmRequest = ConfirmOptions | ConfirmLoader;

export interface ConfirmResult {
  checkbox: boolean;
  extraCheckbox: boolean;
  takeover: boolean;
}

// How one confirm ends, called once. It also tells which confirm is current: a loader or an
// action that settles late checks it.
interface PendingConfirm {
  confirmed: (result: ConfirmResult) => void;
  cancelled: () => void;
  failed: (error: unknown) => void;
}

type Phase =
  | { kind: "loading"; options: ConfirmLoader }
  | { kind: "ready"; options: ConfirmOptions }
  | { kind: "running"; options: ConfirmOptions }
  | { kind: "failed"; options: ConfirmOptions; message: string };

/** What one confirm goes through, from its question to its answer; it draws nothing. */
export function useConfirmState() {
  const [phase, setPhase] = useState<Phase | null>(null);
  const [checkbox, setCheckbox] = useState(false);
  const [extraCheckbox, setExtraCheckbox] = useState(false);
  const [takeover, setTakeover] = useState(false);
  // Set together with the phase: a loader or an action can settle before the
  // next render, and must see which confirm is current.
  const pendingRef = useRef<PendingConfirm | null>(null);
  const returnFocusRef = useRef<HTMLElement | null>(null);
  const cancelButtonRef = useRef<HTMLButtonElement>(null);

  const ready = useCallback((options: ConfirmOptions) => {
    setPhase({ kind: "ready", options });
    setCheckbox(options.checkboxDefault ?? false);
    setExtraCheckbox(false);
    setTakeover(false);
  }, []);

  const close = useCallback((focusAfter?: HTMLElement | null) => {
    pendingRef.current = null;
    returnFocusRef.current = focusAfter ?? null;
    setPhase(null);
  }, []);

  const ask = useCallback(
    (request: ConfirmRequest, pending: PendingConfirm) => {
      pendingRef.current = pending;
      if (!("load" in request)) {
        ready(request);
        return;
      }
      setPhase({ kind: "loading", options: request });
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
    [ready, close],
  );

  const cancel = () => {
    const current = pendingRef.current;
    if (!current || phase === null || phase.kind === "running") {
      return;
    }
    close(phase.options.returnFocus?.(false));
    current.cancelled();
  };

  const accept = async () => {
    const current = pendingRef.current;
    if (!current || phase?.kind !== "ready") {
      return;
    }
    const { options } = phase;
    const result = {
      checkbox: takeover || checkbox,
      extraCheckbox: takeover || extraCheckbox,
      takeover,
    };
    if (options.action) {
      setPhase({ kind: "running", options });
      let next: ConfirmOptions | undefined;
      try {
        next = (await options.action(result)) ?? undefined;
      } catch (error) {
        if (pendingRef.current !== current) {
          current.failed(error);
          return;
        }
        // Commit first: Close is disabled until the failed phase renders.
        flushSync(() => {
          setPhase({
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
    current.confirmed(result);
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
    phase,
    checkbox,
    setCheckbox,
    extraCheckbox,
    setExtraCheckbox,
    takeover,
    setTakeover,
    ask,
    cancel,
    accept,
    cancelButtonRef,
    handleCloseAutoFocus,
  };
}
