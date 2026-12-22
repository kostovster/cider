import { useCallback, useId, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { Loader2, type LucideIcon } from "lucide-react";

import { errorMessage } from "@/lib/api";
import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";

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

/** How `confirm()` rejects when the user cancels or closes the dialog. */
export class ConfirmCancelledError extends Error {
  constructor() {
    super("cancelled");
  }
}

const SPINNER =
  "size-4 animate-spin contain-layout contain-paint will-change-transform motion-reduce:animate-none";

export interface ConfirmResult {
  checkbox: boolean;
  extraCheckbox: boolean;
  takeover: boolean;
}

// Which confirm is current: a loader or an action that settles late checks it.
interface PendingConfirm {
  resolve: (result: ConfirmResult) => void;
  reject: (reason?: unknown) => void;
}

type Phase =
  | { kind: "loading"; options: ConfirmLoader }
  | { kind: "ready"; options: ConfirmOptions }
  | { kind: "running"; options: ConfirmOptions }
  | { kind: "failed"; options: ConfirmOptions; message: string };

export interface UseConfirmDialog {
  confirm: (request: ConfirmRequest) => Promise<ConfirmResult>;
  dialog: React.ReactNode;
}

export function useConfirmDialog(): UseConfirmDialog {
  const [phase, setPhase] = useState<Phase | null>(null);
  const [checkbox, setCheckbox] = useState(false);
  const [extraCheckbox, setExtraCheckbox] = useState(false);
  const [takeover, setTakeover] = useState(false);
  // Set together with the phase: a loader or an action can settle before the
  // next render, and must see which confirm is current.
  const pendingRef = useRef<PendingConfirm | null>(null);
  const returnFocusRef = useRef<HTMLElement | null>(null);
  const cancelButtonRef = useRef<HTMLButtonElement>(null);
  const layout = useLayout();
  const checkboxId = useId();
  const extraCheckboxId = useId();
  const takeoverId = useId();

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

  const confirm = useCallback(
    (request: ConfirmRequest) =>
      new Promise<ConfirmResult>((resolve, reject) => {
        const pending: PendingConfirm = { resolve, reject };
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
                reject(error);
              }
            },
          );
      }),
    [ready, close],
  );

  const cancel = () => {
    const current = pendingRef.current;
    if (!current || phase === null || phase.kind === "running") {
      return;
    }
    close(phase.options.returnFocus?.(false));
    current.reject(new ConfirmCancelledError());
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
          current.reject(error);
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
          current.reject(new ConfirmCancelledError());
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
    current.resolve(result);
  };

  const options = phase === null || phase.kind === "loading" ? null : phase.options;
  const loading = phase?.kind === "loading";
  const running = phase?.kind === "running";
  const failure = phase?.kind === "failed" ? phase.message : null;
  const Icon = options?.icon;
  const ConfirmIcon = options?.confirmIcon;
  const drawn = phase?.options.drawn === true;
  const shape = options?.deleteShape;
  const sheet = shape !== undefined && layout === "phone";
  const heading = (
    <>
      <DialogTitle
        className={
          shape === "title"
            ? "text-section"
            : shape === "file"
              ? sheet
                ? "text-section"
                : "text-subsection"
              : "text-base"
        }
      >
        {phase?.options.title}
      </DialogTitle>
      {loading ? (
        <DialogDescription className="flex items-center gap-2 text-small">
          <Loader2 className={SPINNER} aria-hidden />
          Checking what this change affects…
        </DialogDescription>
      ) : options?.description ? (
        <DialogDescription
          asChild={shape !== undefined}
          className={shape ? "text-body-m text-foreground lg:text-body" : "text-small"}
        >
          {shape ? <div>{options.description}</div> : options.description}
        </DialogDescription>
      ) : null}
    </>
  );
  const checkboxes = (
    <>
      {options?.takeover
        ? checkboxRow({
            id: takeoverId,
            shaped: shape !== undefined,
            checked: takeover,
            // The running button keeps the name it was pressed under.
            disabled: running,
            onChange: setTakeover,
            label: options.takeover.label,
            detail: options.takeover.detail,
          })
        : null}
      {options?.checkboxLabel
        ? checkboxRow({
            id: checkboxId,
            shaped: shape !== undefined,
            checked: takeover || checkbox,
            disabled: takeover,
            onChange: setCheckbox,
            label: options.checkboxLabel,
          })
        : null}
      {options?.extraCheckboxLabel
        ? checkboxRow({
            id: extraCheckboxId,
            shaped: shape !== undefined,
            checked: takeover || extraCheckbox,
            disabled: takeover,
            onChange: setExtraCheckbox,
            label: options.extraCheckboxLabel,
            detail: options.extraCheckboxDetail,
          })
        : null}
    </>
  );
  const alert =
    failure !== null ? (
      <div
        role="alert"
        className="rounded-md bg-status-failed-soft px-3 py-2 text-small text-status-failed"
      >
        {failure}
      </div>
    ) : null;
  const cancelButton = (
    <Button
      ref={cancelButtonRef}
      variant="outline"
      className={cn(
        sheet
          ? "h-11 w-full text-body-m"
          : shape
            ? DESKTOP_ROW_ACTION
            : cn("px-3.5 text-small shadow-none", drawn && "max-lg:h-11"),
        "text-foreground",
      )}
      disabled={running}
      onClick={cancel}
    >
      {failure !== null ? "Close" : (options?.cancelLabel ?? "Cancel")}
    </Button>
  );
  const confirmButton = (
    <Button
      className={cn(
        "rounded-md font-semibold aria-disabled:pointer-events-none aria-disabled:opacity-50",
        phase?.options.tone === undefined &&
          "bg-destructive text-background hover:bg-destructive/90",
        sheet
          ? "h-11 w-full text-body-m"
          : shape
            ? cn(DESKTOP_ROW_ACTION, "border border-transparent")
            : cn("px-3.5 py-2 text-small", drawn && "max-lg:h-11"),
      )}
      disabled={loading || failure !== null}
      // Pending rather than disabled while the action runs: disabling the
      // focused button would drop focus out of the dialog. accept ignores it.
      aria-disabled={running || undefined}
      // Fire-and-forget is safe: accept catches the action's failure and shows it.
      onClick={() => void accept()}
    >
      {running ? (
        <Loader2 className={SPINNER} aria-hidden />
      ) : ConfirmIcon ? (
        <ConfirmIcon className={sheet ? "size-5" : undefined} aria-hidden />
      ) : null}
      {(takeover ? options?.takeover?.confirmLabel : undefined) ??
        options?.confirmLabel ??
        "Confirm"}
    </Button>
  );
  const dialog = (
    <Dialog
      open={phase !== null}
      onOpenChange={(open) => {
        if (!open) {
          cancel();
        }
      }}
    >
      <DialogContent
        data-visual-scope
        aria-busy={loading || running}
        // While the action runs nothing may close the dialog, and after a failure
        // the relabelled Close is the one way out.
        showCloseButton={!running && failure === null && shape === undefined}
        // The delete dialogs open with no control focused, as drawn; Tab reaches the first.
        onOpenAutoFocus={(event) => {
          if (shape !== undefined && event.currentTarget instanceof HTMLElement) {
            event.preventDefault();
            event.currentTarget.focus();
          }
        }}
        onCloseAutoFocus={(event) => {
          const target = returnFocusRef.current;
          returnFocusRef.current = null;
          if (target) {
            event.preventDefault();
            target.focus();
          }
        }}
        className={cn(
          "p-5.5",
          shape === undefined && (Icon ? "sm:max-w-[430px]" : "sm:max-w-[340px]"),
          shape !== undefined && "gap-0 overflow-y-auto p-0",
          shape !== undefined &&
            !sheet &&
            "top-47 left-content-center max-h-[calc(100dvh-12.75rem)] translate-y-0",
          shape === "title" && !sheet && "sm:max-w-[480px]",
          shape === "file" && !sheet && "sm:max-w-[400px]",
          sheet &&
            "top-auto bottom-0 left-0 max-h-[92dvh] max-w-none translate-x-0 translate-y-0 rounded-none rounded-t-2xl border-x-0 border-b-0 pr-(--inset-right) pl-(--inset-left) data-[state=closed]:zoom-out-100 data-[state=open]:zoom-in-100 sm:max-w-none",
        )}
      >
        {shape !== undefined
          ? shapedLayout({
              sheet,
              heading,
              body: (
                <>
                  {checkboxes}
                  {alert}
                </>
              ),
              actions: sheet ? (
                <>
                  {confirmButton}
                  {cancelButton}
                </>
              ) : (
                <>
                  {cancelButton}
                  {confirmButton}
                </>
              ),
            })
          : plainLayout({
              icon: Icon,
              drawn,
              heading,
              body: (
                <>
                  {checkboxes}
                  {alert}
                </>
              ),
              actions: (
                <>
                  {cancelButton}
                  {confirmButton}
                </>
              ),
            })}
      </DialogContent>
    </Dialog>
  );

  return { confirm, dialog };
}

interface LayoutProps {
  heading: React.ReactNode;
  body: React.ReactNode;
  actions: React.ReactNode;
}

function shapedLayout({ sheet, heading, body, actions }: LayoutProps & { sheet: boolean }) {
  return (
    <>
      {sheet ? <div aria-hidden className="mx-auto mt-2 h-1 w-9 rounded-full bg-input" /> : null}
      <DialogHeader
        chrome={false}
        className={cn("text-left", sheet ? "gap-2 px-4 pt-4" : "gap-4 px-6 pt-5")}
      >
        {heading}
      </DialogHeader>
      <div
        className={cn("flex flex-col pt-2 [&>label+label]:pt-0", sheet ? "px-4 pb-2" : "px-6 pb-4")}
      >
        {body}
      </div>
      {sheet ? (
        <div className="flex flex-col gap-2 border-t border-border px-4 pt-2 pb-[max(1rem,var(--inset-bottom))]">
          {actions}
        </div>
      ) : (
        <DialogFooter
          chrome={false}
          className="gap-2 border-t border-border px-6 py-4 sm:justify-end"
        >
          {actions}
        </DialogFooter>
      )}
    </>
  );
}

function plainLayout({
  icon: Icon,
  drawn,
  heading,
  body,
  actions,
}: LayoutProps & { icon: LucideIcon | undefined; drawn: boolean }) {
  return (
    <>
      {Icon ? (
        <div className="flex gap-3.5">
          <span className="inline-flex size-10 shrink-0 items-center justify-center rounded-full bg-status-failed-soft text-status-failed">
            <Icon className="size-5" strokeWidth={2} aria-hidden />
          </span>
          <DialogHeader chrome={false} className={cn("gap-1.5 text-left", drawn && "pr-6")}>
            {heading}
          </DialogHeader>
        </div>
      ) : (
        <DialogHeader chrome={false} className={cn(drawn && "pr-6")}>
          {heading}
        </DialogHeader>
      )}
      {body}
      <DialogFooter
        chrome={false}
        className="-m-5.5 mt-0 gap-2.5 rounded-b-lg border-t border-border bg-card px-4.5 py-3.5"
      >
        {actions}
      </DialogFooter>
    </>
  );
}

function checkboxRow({
  id,
  shaped,
  checked,
  disabled,
  onChange,
  label,
  detail,
}: {
  id: string;
  shaped: boolean;
  checked: boolean;
  disabled: boolean;
  onChange: (checked: boolean) => void;
  label: React.ReactNode;
  detail?: React.ReactNode;
}) {
  if (!shaped) {
    return (
      <label className="flex items-center gap-2 text-sm">
        <Checkbox
          checked={checked}
          disabled={disabled}
          onCheckedChange={(value) => onChange(value === true)}
        />
        {label}
      </label>
    );
  }
  return (
    <label
      className={cn(
        "grid min-h-11 grid-cols-[1.25rem_minmax(0,1fr)] items-start gap-3 py-3",
        disabled ? "cursor-default" : "cursor-pointer",
      )}
    >
      <Checkbox
        className="mt-0.5 data-[state=checked]:border-primary data-[state=checked]:bg-primary data-[state=checked]:text-primary-foreground"
        checked={checked}
        disabled={disabled}
        onCheckedChange={(value) => onChange(value === true)}
        aria-labelledby={`${id}-label`}
        aria-describedby={detail ? `${id}-detail` : undefined}
      />
      <span className="min-w-0">
        <span id={`${id}-label`} className="block text-body-m font-medium lg:text-body">
          {label}
        </span>
        {detail ? (
          <span id={`${id}-detail`} className="block text-small text-muted-foreground">
            {detail}
          </span>
        ) : null}
      </span>
    </label>
  );
}
