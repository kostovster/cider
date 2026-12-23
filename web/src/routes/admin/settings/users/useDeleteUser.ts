import { useState } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, ApiError, type UserView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { useConfirmDialog, type ConfirmOptions } from "@/components/primitives/confirm-dialog";
import { apiKeyCount } from "@/routes/admin/settings/users/user-words";

function deleteConfirm(username: string, keyCount: number): ConfirmOptions {
  return keyCount === 0
    ? {
        title: `Delete user “${username}”?`,
        description: "This cannot be undone.",
        confirmLabel: "Delete user",
      }
    : {
        title: `Delete user “${username}” and revoke ${apiKeyCount(keyCount)}?`,
        description: "Anything using those keys stops working immediately. This cannot be undone.",
        confirmLabel: "Delete and revoke keys",
      };
}

async function accepted(
  confirm: (options: ConfirmOptions) => Promise<unknown>,
  options: ConfirmOptions,
): Promise<boolean> {
  try {
    await confirm(options);
    return true;
  } catch {
    return false;
  }
}

export function useDeleteUser(user: UserView) {
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const [error, setError] = useState<unknown>(null);
  const remove = useMutation({
    mutationFn: (revokeKeys: boolean) => api.deleteUser(user.id, revokeKeys),
  });

  // The listed count can be stale, so the cascade is never sent blind: a 409
  // carries the server's count, and a count other than the one just confirmed
  // is named again before anything is revoked.
  const deleteRevokingKeys = async (confirmedKeys: number, err: unknown): Promise<boolean> => {
    // A 409 without a key count is some other conflict, never a key block.
    if (!(err instanceof ApiError && err.status === 409 && err.apiKeyCount !== undefined)) {
      setError(err);
      return false;
    }
    const ownedKeys = err.apiKeyCount;
    if (
      ownedKeys !== confirmedKeys &&
      !(await accepted(confirm, deleteConfirm(user.username, ownedKeys)))
    ) {
      return false;
    }
    try {
      await remove.mutateAsync(true);
      return true;
    } catch (retryErr) {
      setError(retryErr);
      return false;
    }
  };

  const run = async () => {
    setError(null);
    const confirmedKeys = user.api_key_count;
    if (!(await accepted(confirm, deleteConfirm(user.username, confirmedKeys)))) {
      return;
    }
    try {
      await remove.mutateAsync(false);
    } catch (err) {
      if (!(await deleteRevokingKeys(confirmedKeys, err))) {
        return;
      }
    }
    toast.success(`Deleted ${user.username}`);
    // Fire-and-forget is safe: a failed refetch surfaces in the list's error state.
    void queryClient.invalidateQueries({ queryKey: queryKeys.users() });
  };

  return { run, pending: remove.isPending, error, dialog };
}
