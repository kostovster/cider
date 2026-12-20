/**
 * Dialogs that hold a form. While the form is dirty, Esc, an
 * overlay click, the close button and Cancel ask "Discard changes?" before the
 * dialog closes; while it is clean they close at once. With a `guardId` the
 * dialog also registers with the unsaved-changes guard, so a route change with
 * a dirty dialog open is caught; without one it works outside the provider.
 * Choosing Discard stops the dialog counting as dirty until its form next
 * reports clean, so an editor that stays mounted while closed does not keep
 * the guard up.
 */
import { useRef } from "react";

import { useConfirmDialog } from "@/components/primitives/confirm-dialog";
import {
  useOptionalDirtyRegistration,
  type GuardId,
} from "@/components/primitives/unsaved-changes";

type GuardedCloseOptions = {
  isDirty: boolean;
  onClose: () => void;
} & ({ guardId?: undefined; guardLabel?: undefined } | { guardId: GuardId; guardLabel: string });

export function useGuardedClose({ isDirty, onClose, guardId, guardLabel }: GuardedCloseOptions): {
  onOpenChange: (open: boolean) => void;
  requestClose: () => void;
  contentProps: {
    onEscapeKeyDown: (e: KeyboardEvent) => void;
    onInteractOutside: (e: Event) => void;
  };
  discardDialog: React.ReactNode;
} {
  const discardRegistration = useOptionalDirtyRegistration(guardId, guardLabel ?? "", isDirty);
  const { confirm, dialog } = useConfirmDialog();

  const confirmClose = async () => {
    try {
      await confirm({
        title: "Discard changes?",
        description: "Your changes in this dialog have not been saved.",
        cancelLabel: "Keep editing",
        confirmLabel: "Discard",
      });
    } catch {
      return;
    }
    discardRegistration();
    onClose();
  };

  const requestClose = () => {
    if (!isDirty) {
      onClose();
      return;
    }
    void confirmClose();
  };

  const interceptWhileDirty = (e: Event) => {
    // A modal dialog already vetoes focus leaving it, including focus moving
    // into the discard prompt itself; only a live dismissal needs the prompt.
    if (!isDirty || e.defaultPrevented) {
      return;
    }
    e.preventDefault();
    void confirmClose();
  };

  return {
    onOpenChange: (open) => {
      if (!open) {
        requestClose();
      }
    },
    requestClose,
    contentProps: {
      onEscapeKeyDown: interceptWhileDirty,
      onInteractOutside: interceptWhileDirty,
    },
    discardDialog: dialog,
  };
}

/** Return focus to a stable element after a dialog opened from a menu item (the item unmounts). */
export function useReturnFocus<T extends HTMLElement>(): {
  ref: React.RefObject<T | null>;
  onCloseAutoFocus: (e: Event) => void;
} {
  const ref = useRef<T | null>(null);
  return {
    ref,
    onCloseAutoFocus: (e) => {
      const target = ref.current;
      if (!target) {
        return;
      }
      e.preventDefault();
      target.focus();
    },
  };
}
