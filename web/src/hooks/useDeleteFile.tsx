import { useCallback } from "react";
import { toast } from "sonner";

import { isNotFound, type DeleteFileOutcome, type FileDeletePurpose } from "@/lib/api";
import { anotherCopySearch, deleteFileMessage } from "@/lib/deleteFile";
import { fileName } from "@/lib/format";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";

interface FileDelete {
  path: string;
  detail: string;
  // A warning for a file that backs more than the row it was picked from.
  note?: string;
  // What else its search looks for: the tracks its album already lacks. `null` for a file
  // cider never searches for, which is offered no other copy.
  anotherCopy: { readonly missingTracks: number } | null;
  // Downloaded for this one song: blocking its release then holds for the song alone.
  forOneSong?: boolean;
  remove: (purpose: FileDeletePurpose) => Promise<DeleteFileOutcome>;
  // Runs after a delete, or when the file was already gone.
  refresh: () => void;
}

interface UseDeleteFile {
  deleteFile: (file: FileDelete) => Promise<void>;
  dialog: React.ReactNode;
}

/**
 * `deleteFile` opens the dialog with "Get another copy" off, "Delete from disk" ticked and
 * "Blocklist this release" off.
 */
export function useDeleteFile(): UseDeleteFile {
  const { confirm, dialog } = useConfirmDialog();

  const deleteFile = useCallback(
    async (file: FileDelete) => {
      const done: { message?: string } = {};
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
          extraCheckboxLabel: file.forOneSong
            ? "Block this release for this song"
            : "Blocklist this release",
          extraCheckboxDetail: file.forOneSong
            ? "It won’t be grabbed for this song again"
            : "It won’t be grabbed again",
          takeover:
            file.anotherCopy === null
              ? undefined
              : {
                  label: "Get another copy",
                  detail: anotherCopySearch(file.anotherCopy.missingTracks),
                  confirmLabel: "Get another copy",
                },
          action: async (choices) => {
            const purpose: FileDeletePurpose = choices.takeover
              ? { kind: "get_another" }
              : { kind: "delete", fromDisk: choices.checkbox, blocklist: choices.extraCheckbox };
            try {
              done.message = deleteFileMessage(await file.remove(purpose), purpose.kind);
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
      if (done.message !== undefined) {
        toast.success(done.message);
      }
      file.refresh();
    },
    [confirm],
  );

  return { deleteFile, dialog };
}
