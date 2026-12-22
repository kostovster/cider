import { useCallback } from "react";
import { useNavigate } from "react-router";
import { useQueryClient, type QueryKey } from "@tanstack/react-query";
import { toast } from "sonner";
import { Trash2 } from "lucide-react";

import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { forgetInLookups } from "@/lib/lookups";
import { queryKeys } from "@/lib/queryKeys";
import type { TitleKind } from "@/lib/titlePath";
import { invalidateLibrary } from "@/lib/ws";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";

interface TitleDelete {
  name: string;
  // Names the confirm button too: "Delete series".
  kind: TitleKind;
  id: number;
  // What leaves cider: "MobLand, its 20 episodes and their history leave cider."
  leaving: string;
  remove: (deleteFiles: boolean) => Promise<void>;
  // The page to leave for.
  leaveFor: string;
}

// Under it lie the reads of the title's own page.
const TITLE_KEY = {
  movie: queryKeys.movie,
  series: queryKeys.series,
  artist: queryKeys.artist,
  album: queryKeys.album,
} as const satisfies Record<TitleKind, (id: number) => QueryKey>;

interface UseDeleteTitle {
  deleteTitle: (title: TitleDelete) => Promise<boolean>;
  dialog: React.ReactNode;
}

/**
 * `deleteTitle` opens the dialog with "Also delete files" unticked; it resolves `true` once
 * the title is deleted and its page left, its reads dropped, no lookup calls it held and its
 * library is re-read, `false` when the dialog is cancelled.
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
          confirmLabel: `Delete ${title.kind}`,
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
      const { kind, id } = title;
      // The page unmounts before its reads go: a band still mounted would read the title again.
      await navigate(title.leaveFor, { flushSync: true });
      queryClient.removeQueries({ queryKey: TITLE_KEY[kind](id) });
      forgetInLookups(queryClient, { kind, id });
      await invalidateLibrary(queryClient, TITLE_LIBRARY[kind]);
      return true;
    },
    [confirm, navigate, queryClient],
  );

  return { deleteTitle, dialog };
}
