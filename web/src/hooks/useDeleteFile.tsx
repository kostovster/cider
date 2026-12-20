import { useCallback } from "react";
import { toast } from "sonner";

import { isNotFound, type DeleteFileOutcome } from "@/lib/api";
import { deleteFileMessage } from "@/lib/deleteFile";
import { fileName } from "@/lib/format";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";

interface FileDelete {
  path: string;
  detail: string;
  // A warning for a file that backs more than the row it was picked from.
  note?: string;
  remove: (deleteFromDisk: boolean, blocklistRelease: boolean) => Promise<DeleteFileOutcome>;
  // Runs after a delete, or when the file was already gone.
  refresh: () => void;
}

interface UseDeleteFile {
  deleteFile: (file: FileDelete) => Promise<void>;
  dialog: React.ReactNode;
}

/** `deleteFile` opens the dialog with "Delete from disk" ticked and "Blocklist this release" off. */
export function useDeleteFile(): UseDeleteFile {
  const { confirm, dialog } = useConfirmDialog();

  const deleteFile = useCallback(
    async (file: FileDelete) => {
      const done: { outcome?: DeleteFileOutcome } = {};
      try {
        await confirm({
          deleteShape: "file",
          title: "Delete this file?",
          description: (
            <>
              <span className="block font-mono text-small wrap-anywhere">
                {fileName(file.path)}
              </span>
              <span className="block text-small text-muted-foreground">{file.detail}</span>
              {file.note ? <span className="mt-2 block text-small">{file.note}</span> : null}
            </>
          ),
          confirmLabel: "Delete file",
          checkboxLabel: "Delete from disk",
          checkboxDefault: true,
          extraCheckboxLabel: "Blocklist this release",
          extraCheckboxDetail: "It won’t be grabbed again",
          action: async (choices) => {
            try {
              done.outcome = await file.remove(choices.checkbox, choices.extraCheckbox);
            } catch (error) {
              // A 404 means another delete or a library sweep removed the file since the list loaded, so the list re-reads.
              if (isNotFound(error)) {
                file.refresh();
              }
              throw error;
            }
          },
        });
      } catch (error) {
        if (error instanceof ConfirmCancelledError) {
          return;
        }
        throw error;
      }
      if (done.outcome) {
        toast.success(deleteFileMessage(done.outcome));
      }
      file.refresh();
    },
    [confirm],
  );

  return { deleteFile, dialog };
}
