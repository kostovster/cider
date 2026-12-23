import type { ReactNode } from "react";

import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import { useOpenOnAnchor } from "@/hooks/useOpenOnAnchor";
import type { SettingsAnchor } from "@/routes/admin/settings/settings-registry";

export interface EditPane {
  open: boolean;
  openPane: () => void;
  /** Closes without asking, as after a save. */
  close: () => void;
}

/**
 * An in-place edit pane's open state: opened by its row, by a navigation to `#anchor`, or from
 * the start with `startOpen`.
 */
export function useEditPane(anchor: SettingsAnchor, startOpen = false): EditPane {
  const [open, setOpen] = useOpenOnAnchor(anchor, { startOpen });
  return { open, openPane: () => setOpen(true), close: () => setOpen(false) };
}

/**
 * Opens a closed pane and closes an open one, dropping its form's edits through
 * `onDiscard` and asking first while `isDirty`; render `discardDialog` beside it.
 */
export function usePaneToggle(
  pane: EditPane,
  { isDirty, onDiscard }: { isDirty: boolean; onDiscard: () => void },
): { toggle: () => void; discardDialog: ReactNode } {
  const guard = useGuardedClose({
    isDirty,
    onClose: () => {
      onDiscard();
      pane.close();
    },
  });
  return {
    toggle: pane.open ? guard.requestClose : pane.openPane,
    discardDialog: guard.discardDialog,
  };
}
