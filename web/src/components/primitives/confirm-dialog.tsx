import { useCallback } from "react";

import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { DeleteConfirmContent, PlainConfirmContent } from "@/components/primitives/confirm-content";
import {
  useConfirmState,
  type ConfirmOptions,
  type ConfirmRequest,
  type DeleteConfirm,
  type PlainConfirm,
} from "@/components/primitives/confirm-state";
import { Dialog, DialogContent } from "@/components/ui/dialog";

export type { ConfirmOptions, ConfirmRequest, DeleteConfirm, PlainConfirm };

/** How `confirm()` rejects when the user cancels or closes the dialog. */
export class ConfirmCancelledError extends Error {
  constructor() {
    super("cancelled");
  }
}

const SHEET =
  "top-auto bottom-0 left-0 max-h-[92dvh] max-w-none translate-x-0 translate-y-0 rounded-none rounded-t-2xl border-x-0 border-b-0 pr-(--inset-right) pl-(--inset-left) data-[state=closed]:zoom-out-100 data-[state=open]:zoom-in-100 sm:max-w-none";

const DESKTOP = "top-47 left-content-center max-h-[calc(100dvh-12.75rem)] translate-y-0";

const DESKTOP_WIDTH = { title: "sm:max-w-[480px]", file: "sm:max-w-[400px]" } as const;

export interface UseConfirmDialog {
  confirm: (request: ConfirmRequest) => Promise<void>;
  dialog: React.ReactNode;
}

export function useConfirmDialog(): UseConfirmDialog {
  const { phase, asked, ask, cancel, accept, cancelButtonRef, handleCloseAutoFocus } =
    useConfirmState();
  const layout = useLayout();
  const confirm = useCallback(
    (request: ConfirmRequest) =>
      new Promise<void>((resolve, reject) => {
        ask(request, {
          confirmed: resolve,
          cancelled: () => reject(new ConfirmCancelledError()),
          failed: reject,
        });
      }),
    [ask],
  );

  const options = phase?.options;
  const deletion = options?.deleteShape === undefined ? null : options;
  const plain: Partial<PlainConfirm> = options?.deleteShape === undefined ? (options ?? {}) : {};
  const loading = phase?.kind === "loading";
  const running = phase?.kind === "running";
  const failure = phase?.kind === "failed" ? phase.message : null;
  const progress = { running, failure, cancelButtonRef, cancel, accept };
  const sheet = layout === "phone";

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
        showCloseButton={!running && failure === null && deletion === null}
        // The delete dialogs open with no control focused, as drawn; Tab reaches the first.
        onOpenAutoFocus={(event) => {
          if (deletion !== null && event.currentTarget instanceof HTMLElement) {
            event.preventDefault();
            event.currentTarget.focus();
          }
        }}
        onCloseAutoFocus={handleCloseAutoFocus}
        className={
          deletion === null
            ? cn("p-5.5", plain.icon ? "sm:max-w-[430px]" : "sm:max-w-[340px]")
            : cn(
                "gap-0 overflow-y-auto p-0",
                sheet ? SHEET : cn(DESKTOP, DESKTOP_WIDTH[deletion.deleteShape]),
              )
        }
      >
        {deletion === null ? (
          <PlainConfirmContent options={plain} loading={loading} progress={progress} />
        ) : (
          <DeleteConfirmContent key={asked} options={deletion} sheet={sheet} progress={progress} />
        )}
      </DialogContent>
    </Dialog>
  );

  return { confirm, dialog };
}
