import { useMutation, useQueryClient } from "@tanstack/react-query";

import { api, type WebhooksSettingsView } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";

/** Writes the local-network switch into the row just read, its other settings as they are. */
export function writeAllowPrivate(
  { updated_at: _updatedAt, ...fresh }: WebhooksSettingsView,
  allowed: boolean,
): Promise<WebhooksSettingsView> {
  return api.updateWebhooksSettings({ ...fresh, allow_private: allowed });
}

/**
 * Turns the local-network switch on, its row read from the API right before the write, in turn
 * with the switch's own writes in Settings › Network.
 */
export function useAllowHomeNetwork() {
  const queryClient = useQueryClient();
  const rowKey = queryKeys.webhooksSettings();
  return useMutation({
    scope: { id: rowKey.join(":") },
    mutationFn: async () => writeAllowPrivate(await api.getWebhooksSettings(), true),
    onSuccess: () => {
      // invalidateQueries never rejects; a failed refetch shows in the switch's own error state.
      void queryClient.invalidateQueries({ queryKey: rowKey });
    },
  });
}
