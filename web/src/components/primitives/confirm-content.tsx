import { useId, useState } from "react";
import { Loader2, type LucideIcon } from "lucide-react";

import { cn } from "@/lib/utils";
import type { ConfirmOptions, ConfirmState } from "@/components/primitives/confirm-state";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";

const SPINNER =
  "size-4 animate-spin contain-layout contain-paint will-change-transform motion-reduce:animate-none";

interface Progress extends Pick<ConfirmState, "cancelButtonRef" | "cancel" | "accept"> {
  running: boolean;
  failure: string | null;
}

/** A plain question; with no `options` what its dialog holds while it closes. */
export function PlainConfirmContent({
  options,
  loading,
  progress,
}: {
  options: Partial<ConfirmOptions>;
  loading: boolean;
  progress: Progress;
}) {
  const { icon: Icon, drawn = false } = options;
  const heading = (
    <>
      <DialogTitle className="text-base">{options.title}</DialogTitle>
      {loading ? (
        <DialogDescription className="flex items-center gap-2 text-small">
          <Loader2 className={SPINNER} aria-hidden />
          Checking what this change affects…
        </DialogDescription>
      ) : options.description ? (
        <DialogDescription className="text-small">{options.description}</DialogDescription>
      ) : null}
    </>
  );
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
      <Failure message={progress.failure} />
      <DialogFooter
        chrome={false}
        className="-m-5.5 mt-0 gap-2.5 rounded-b-lg border-t border-border bg-card px-4.5 py-3.5"
      >
        <CancelButton
          progress={progress}
          label={options.cancelLabel}
          className={cn("px-3.5 text-small shadow-none", drawn && "max-lg:h-11")}
        />
        <ConfirmButton
          progress={progress}
          disabled={loading}
          tone={options.tone}
          className={cn("px-3.5 py-2 text-small", drawn && "max-lg:h-11")}
          onConfirm={() =>
            progress.accept({ checkbox: false, extraCheckbox: false, takeover: false })
          }
        >
          {options.confirmLabel}
        </ConfirmButton>
      </DialogFooter>
    </>
  );
}

/** The delete dialog of a title or a file, as a bottom sheet where `sheet` is set. */
export function DeleteConfirmContent({
  options,
  sheet,
  progress,
}: {
  options: ConfirmOptions;
  sheet: boolean;
  progress: Progress;
}) {
  const [checkbox, setCheckbox] = useState(options.checkboxDefault ?? false);
  const [extraCheckbox, setExtraCheckbox] = useState(false);
  const [takeover, setTakeover] = useState(false);
  const cancelButton = (
    <CancelButton
      progress={progress}
      className={sheet ? "h-11 w-full text-body-m" : DESKTOP_ROW_ACTION}
    />
  );
  const confirmButton = (
    <ConfirmButton
      progress={progress}
      icon={options.confirmIcon}
      iconClassName={sheet ? "size-5" : undefined}
      className={
        sheet ? "h-11 w-full text-body-m" : cn(DESKTOP_ROW_ACTION, "border border-transparent")
      }
      onConfirm={() =>
        progress.accept({
          checkbox: takeover || checkbox,
          extraCheckbox: takeover || extraCheckbox,
          takeover,
        })
      }
    >
      {(takeover ? options.takeover?.confirmLabel : undefined) ?? options.confirmLabel}
    </ConfirmButton>
  );
  return (
    <>
      {sheet ? <div aria-hidden className="mx-auto mt-2 h-1 w-9 rounded-full bg-input" /> : null}
      <DialogHeader
        chrome={false}
        className={cn("text-left", sheet ? "gap-2 px-4 pt-4" : "gap-4 px-6 pt-5")}
      >
        <DialogTitle
          className={options.deleteShape === "file" && !sheet ? "text-subsection" : "text-section"}
        >
          {options.title}
        </DialogTitle>
        {options.description ? (
          <DialogDescription asChild className="text-body-m text-foreground lg:text-body">
            <div>{options.description}</div>
          </DialogDescription>
        ) : null}
      </DialogHeader>
      <div
        className={cn("flex flex-col pt-2 [&>label+label]:pt-0", sheet ? "px-4 pb-2" : "px-6 pb-4")}
      >
        {options.takeover ? (
          <CheckboxRow
            checked={takeover}
            // The running button keeps the name it was pressed under.
            disabled={progress.running}
            onChange={setTakeover}
            label={options.takeover.label}
            detail={options.takeover.detail}
          />
        ) : null}
        <CheckboxRow
          checked={takeover || checkbox}
          disabled={takeover}
          onChange={setCheckbox}
          label={options.checkboxLabel}
        />
        {options.extraCheckboxLabel ? (
          <CheckboxRow
            checked={takeover || extraCheckbox}
            disabled={takeover}
            onChange={setExtraCheckbox}
            label={options.extraCheckboxLabel}
            detail={options.extraCheckboxDetail}
          />
        ) : null}
        <Failure message={progress.failure} />
      </div>
      {sheet ? (
        <div className="flex flex-col gap-2 border-t border-border px-4 pt-2 pb-[max(1rem,var(--inset-bottom))]">
          {confirmButton}
          {cancelButton}
        </div>
      ) : (
        <DialogFooter
          chrome={false}
          className="gap-2 border-t border-border px-6 py-4 sm:justify-end"
        >
          {cancelButton}
          {confirmButton}
        </DialogFooter>
      )}
    </>
  );
}

function CancelButton({
  progress,
  label = "Cancel",
  className,
}: {
  progress: Progress;
  label?: string | undefined;
  className: string;
}) {
  return (
    <Button
      ref={progress.cancelButtonRef}
      variant="outline"
      className={cn(className, "text-foreground")}
      disabled={progress.running}
      onClick={progress.cancel}
    >
      {progress.failure !== null ? "Close" : label}
    </Button>
  );
}

function ConfirmButton({
  progress: { running, failure },
  disabled = false,
  tone,
  icon: Icon,
  iconClassName,
  className,
  onConfirm,
  children = "Confirm",
}: {
  progress: Progress;
  disabled?: boolean;
  tone?: ConfirmOptions["tone"] | undefined;
  icon?: LucideIcon | undefined;
  iconClassName?: string | undefined;
  className: string;
  onConfirm: () => Promise<void>;
  children: string | undefined;
}) {
  return (
    <Button
      className={cn(
        "rounded-md font-semibold aria-disabled:pointer-events-none aria-disabled:opacity-50",
        tone === undefined && "bg-destructive text-background hover:bg-destructive/90",
        className,
      )}
      disabled={disabled || failure !== null}
      // Pending rather than disabled while the action runs: disabling the
      // focused button would drop focus out of the dialog. accept ignores it.
      aria-disabled={running || undefined}
      // Fire-and-forget is safe: accept catches the action's failure and shows it.
      onClick={() => void onConfirm()}
    >
      {running ? (
        <Loader2 className={SPINNER} aria-hidden />
      ) : Icon ? (
        <Icon className={iconClassName} aria-hidden />
      ) : null}
      {children}
    </Button>
  );
}

function Failure({ message }: { message: string | null }) {
  return message === null ? null : (
    <div
      role="alert"
      className="rounded-md bg-status-failed-soft px-3 py-2 text-small text-status-failed"
    >
      {message}
    </div>
  );
}

function CheckboxRow({
  checked,
  disabled,
  onChange,
  label,
  detail,
}: {
  checked: boolean;
  disabled: boolean;
  onChange: (checked: boolean) => void;
  label: React.ReactNode;
  detail?: React.ReactNode;
}) {
  const id = useId();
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
