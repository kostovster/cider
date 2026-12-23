import { useCallback, useId } from "react";
import { Loader2, type LucideIcon } from "lucide-react";

import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import {
  useConfirmState,
  type ConfirmOptions,
  type ConfirmRequest,
  type ConfirmResult,
} from "@/components/primitives/confirm-state";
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

export type { ConfirmOptions, ConfirmRequest };

/** How `confirm()` rejects when the user cancels or closes the dialog. */
export class ConfirmCancelledError extends Error {
  constructor() {
    super("cancelled");
  }
}

const SPINNER =
  "size-4 animate-spin contain-layout contain-paint will-change-transform motion-reduce:animate-none";

export interface UseConfirmDialog {
  confirm: (request: ConfirmRequest) => Promise<ConfirmResult>;
  dialog: React.ReactNode;
}

export function useConfirmDialog(): UseConfirmDialog {
  const {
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
  } = useConfirmState();
  const confirm = useCallback(
    (request: ConfirmRequest) =>
      new Promise<ConfirmResult>((resolve, reject) => {
        ask(request, {
          confirmed: resolve,
          cancelled: () => reject(new ConfirmCancelledError()),
          failed: reject,
        });
      }),
    [ask],
  );
  const layout = useLayout();
  const checkboxId = useId();
  const extraCheckboxId = useId();
  const takeoverId = useId();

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
        onCloseAutoFocus={handleCloseAutoFocus}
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
