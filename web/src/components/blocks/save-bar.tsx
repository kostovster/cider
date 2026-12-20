import { Button } from "@/components/ui/button";

export interface SaveBarProps {
  isDirty: boolean;
  isSaving: boolean;
  /** Why the last save failed, shown in the bar. */
  error: string | null;
  onDiscard: () => void;
  /** Reads "Save and restart": the save restarts cider. */
  restarts?: boolean;
}

/**
 * The contextual save bar of an explicit-save settings form, inside its `<form>`
 * (Save submits it): "Unsaved changes", Discard and Save, shown only while the
 * form is dirty and kept in view at the foot of the screen while the form is.
 */
export function SaveBar({ isDirty, isSaving, error, onDiscard, restarts = false }: SaveBarProps) {
  if (!isDirty) {
    return null;
  }
  const saveLabel = restarts ? "Save and restart" : "Save";
  return (
    <div
      data-slot="save-bar"
      className="sticky bottom-4 z-30 flex min-h-14 flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-input bg-secondary py-2 pr-2 pl-4 shadow-card max-lg:bottom-[calc(var(--tab-bar-height)+var(--inset-bottom)+8px)]"
    >
      <div className="min-w-0 flex-1">
        <p role="status" aria-live="polite" className="text-body font-medium max-lg:text-body-m">
          {isSaving ? "Saving…" : "Unsaved changes"}
        </p>
        {error === null ? null : (
          <p role="alert" className="text-small text-status-failed">
            {error}
          </p>
        )}
      </div>
      <div className="flex shrink-0 items-center gap-2">
        <Button
          type="button"
          variant="outline"
          className="max-lg:h-11"
          disabled={isSaving}
          onClick={onDiscard}
        >
          Discard
        </Button>
        <Button type="submit" className="max-lg:h-11" disabled={isSaving}>
          {saveLabel}
        </Button>
      </div>
    </div>
  );
}
