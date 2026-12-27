/**
 * One autosaving settings switch: label and
 * description on the left, the switch on the right, and the save status inline
 * under the label in a polite live region, so a screen reader hears "Saving…",
 * "Saved" or the failure without a focus change. State comes from
 * `useAutosaveSwitch`; the row also mounts that hook's confirm dialog.
 */
import type { AutosaveSwitchState } from "@/hooks/useAutosaveSwitch";
import { useLayout } from "@/hooks/useLayout";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { cn } from "@/lib/utils";

export interface SettingsSwitchRowProps {
  state: AutosaveSwitchState;
  label: string;
  description?: React.ReactNode;
  id: string;
}

/**
 * A switch's save status in a polite live region, a failure in red. A `quiet` status
 * shows only a failure; Saving… and Saved reach screen readers alone.
 */
export function SwitchSaveStatus({
  state,
  quiet = false,
  className,
}: {
  state: AutosaveSwitchState;
  quiet?: boolean;
  className?: string;
}) {
  const failed = state.status === "error";
  return (
    <span
      role="status"
      aria-live="polite"
      className={cn(
        quiet && !failed ? "sr-only" : className,
        failed ? "text-status-failed" : "text-muted-foreground",
      )}
    >
      {state.statusText}
    </span>
  );
}

/** The place of a switch whose setting could not be read: its label, why, and Retry. */
export function UnreadSwitchRow({
  label,
  message,
  onRetry,
}: {
  label: string;
  message: string;
  onRetry: () => void;
}) {
  const layout = useLayout();
  return (
    <div className="flex min-h-8 items-center justify-between gap-4">
      <div className="min-w-0">
        <p className="text-body-m lg:text-body">{label}</p>
        <p role="alert" className="text-small text-status-failed">
          {message}
        </p>
      </div>
      <Button
        variant="outline"
        className={layout === "desktop" ? DESKTOP_ROW_ACTION : "h-11 px-3 text-body"}
        onClick={onRetry}
      >
        Retry
      </Button>
    </div>
  );
}

export function SettingsSwitchRow({ state, label, description, id }: SettingsSwitchRowProps) {
  const labelId = `${id}-label`;
  const descriptionId = `${id}-description`;

  return (
    <div className="@container">
      <label
        htmlFor={id}
        className="flex items-start justify-between gap-x-4 @max-[9rem]:flex-wrap @max-[9rem]:justify-end"
      >
        <span className="flex min-w-0 flex-col gap-1 @max-[9rem]:basis-full">
          <span id={labelId} className="text-sm font-medium">
            {label}
          </span>
          {description ? (
            <span id={descriptionId} className="text-xs text-muted-foreground">
              {description}
            </span>
          ) : null}
          <SwitchSaveStatus state={state} className="min-h-4 text-xs wrap-anywhere" />
        </span>
        <span className="flex min-h-11 shrink-0 items-center sm:min-h-6">
          <Switch
            id={id}
            checked={state.checked ?? false}
            disabled={state.disabled}
            onCheckedChange={state.onCheckedChange}
            aria-labelledby={labelId}
            aria-describedby={description ? descriptionId : undefined}
          />
        </span>
      </label>
      {state.confirmDialog}
    </div>
  );
}
