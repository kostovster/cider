import type { RefObject } from "react";
import { useQueryClient, type QueryKey } from "@tanstack/react-query";
import { Trash2 } from "lucide-react";
import { toast } from "sonner";

import { errorMessage } from "@/lib/api";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { useReturnFocus } from "@/components/primitives/guarded-dialog";

/**
 * A profile's Delete: it confirms, deletes, toasts and re-reads `listKey`. Focus goes to
 * `focusAfterDelete` once the profile is gone, else back to the menu `menuRef` names.
 */
export function useDeleteProfile({
  profile,
  description,
  remove: deleteProfile,
  deletedToast,
  listKey,
  focusAfterDelete,
}: {
  profile: { name: string };
  description: string;
  remove: () => Promise<void>;
  deletedToast: string;
  listKey: QueryKey;
  focusAfterDelete: RefObject<HTMLElement | null>;
}) {
  const queryClient = useQueryClient();
  const returnFocus = useReturnFocus<HTMLButtonElement>();
  const { confirm, dialog } = useConfirmDialog();
  const remove = async () => {
    let requested = false;
    try {
      await confirm({
        title: `Delete “${profile.name}”?`,
        description,
        confirmLabel: "Delete",
        icon: Trash2,
        drawn: true,
        action: () => {
          requested = true;
          return deleteProfile();
        },
        returnFocus: (deleted) => (deleted ? focusAfterDelete.current : returnFocus.ref.current),
      });
      toast.success(deletedToast);
    } catch (err) {
      // Only a delete whose dialog another confirm replaced fails out here, so
      // its failure has nowhere else to show.
      if (!(err instanceof ConfirmCancelledError)) {
        toast.error(errorMessage(err, "Failed to delete profile."));
      }
    } finally {
      // A failed delete may still have changed the list (a 404 for a profile
      // deleted elsewhere), so refresh however a sent request ends; a plain
      // cancel sent nothing.
      if (requested) {
        await queryClient.invalidateQueries({ queryKey: listKey });
      }
    }
  };
  return { remove, menuRef: returnFocus.ref, dialog };
}
