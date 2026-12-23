import { useMutation } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, type RootFolderView } from "@/lib/api";
import { useRootFoldersChanged } from "@/hooks/useRootFoldersChanged";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";

export function useAcceptCopies() {
  const rootFoldersChanged = useRootFoldersChanged();
  return useMutation({
    mutationFn: (folder: RootFolderView) => api.acceptRootFolderCopies(folder.id),
    onSuccess: (_, folder) => {
      toast.success(`Copies accepted for ${folder.path}`);
    },
    onSettled: rootFoldersChanged,
  });
}

export function useDeleteRootFolder() {
  const rootFoldersChanged = useRootFoldersChanged();
  const { confirm, dialog } = useConfirmDialog();
  // False after a cancel, or a Close on a refused delete.
  const remove = async (
    folder: RootFolderView,
    returnFocus?: (deleted: boolean) => HTMLElement | null,
  ): Promise<boolean> => {
    try {
      await confirm({
        title: "Delete root folder?",
        description: `${folder.path} leaves the root folders. Files on disk are not removed.`,
        confirmLabel: "Delete",
        action: () => api.deleteRootFolder(folder.id),
        ...(returnFocus === undefined ? {} : { returnFocus }),
      });
      toast.success("Root folder removed");
      return true;
    } catch (err) {
      if (!(err instanceof ConfirmCancelledError)) {
        throw err;
      }
      return false;
    } finally {
      // A refused delete may still mean the list moved on, so refresh however it ends.
      await rootFoldersChanged();
    }
  };
  return { remove, dialog };
}
