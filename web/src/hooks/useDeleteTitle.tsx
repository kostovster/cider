import { useCallback } from "react";
import { useNavigate } from "react-router";
import { useQueryClient, type QueryKey } from "@tanstack/react-query";
import { toast } from "sonner";
import { Trash2 } from "lucide-react";

import type { LibraryMediaView } from "@/lib/api";
import { invalidateLibrary } from "@/lib/ws";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";

interface TitleDelete {
  name: string;
  // Names the confirm button: "Delete series".
  noun: "movie" | "series" | "artist" | "album";
  // What leaves cider: "MobLand, its 20 episodes and their history leave cider."
  leaving: string;
  remove: (deleteFiles: boolean) => Promise<void>;
  // The page to leave for, the title's cached reads and the library they belong to.
  leave: { to: string; titleKey: QueryKey; media: LibraryMediaView };
}

interface UseDeleteTitle {
  deleteTitle: (title: TitleDelete) => Promise<boolean>;
  dialog: React.ReactNode;
}

/**
 * `deleteTitle` opens the dialog with "Also delete files" unticked; it resolves `true` once
 * the title is deleted and its page left, its reads dropped and its library re-read, `false`
 * when the dialog is cancelled.
 */
export function useDeleteTitle(): UseDeleteTitle {
  const { confirm, dialog } = useConfirmDialog();
  const queryClient = useQueryClient();
  const navigate = useNavigate();

  const deleteTitle = useCallback(
    async (title: TitleDelete) => {
      try {
        await confirm({
          deleteShape: "title",
          title: `Delete ${title.name}?`,
          description: title.leaving,
          confirmLabel: `Delete ${title.noun}`,
          confirmIcon: Trash2,
          checkboxLabel: "Also delete files",
          checkboxDefault: false,
          action: (choices) => title.remove(choices.checkbox),
        });
      } catch (error) {
        if (error instanceof ConfirmCancelledError) {
          return false;
        }
        throw error;
      }
      toast.success(`Deleted “${title.name}”`);
      const { to, titleKey, media } = title.leave;
      // The page unmounts before its reads go: a band still mounted would read the title again.
      await navigate(to, { flushSync: true });
      queryClient.removeQueries({ queryKey: titleKey });
      await invalidateLibrary(queryClient, media);
      return true;
    },
    [confirm, navigate, queryClient],
  );

  return { deleteTitle, dialog };
}
