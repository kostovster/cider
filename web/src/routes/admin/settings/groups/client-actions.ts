import type { RefObject } from "react";

import { api } from "@/lib/api";
import type { DownloadClientView } from "@/lib/api";
import { useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { useConnectionsChanged } from "@/hooks/useConnectionsChanged";
import { useConnectionTests } from "./connection-test";

export type ClientActions = ReturnType<typeof useClientActions>;

/**
 * What a download client's row does: test it, enable it at once, and disable or delete it
 * after a confirm; a delete leaves the focus on `addButton`. The caller renders `dialog`.
 */
export function useClientActions(addButton: RefObject<HTMLButtonElement | null>) {
  const { confirm, dialog } = useConfirmDialog();
  const refresh = useConnectionsChanged();
  const { test, isTesting, note, write } = useConnectionTests<DownloadClientView>({
    run: (client) => api.testDownloadClient(client.id),
    refresh,
    passed: (client) => `${client.name} answered`,
  });

  const enable = (client: DownloadClientView) =>
    write(
      client.id,
      () => api.updateDownloadClient(client.id, { enabled: true }),
      `Couldn't enable ${client.name}.`,
    );

  const disable = (client: DownloadClientView) =>
    write(
      client.id,
      () =>
        confirm({
          title: `Disable ${client.name}?`,
          description: "cider stops sending downloads to this client until you enable it again.",
          confirmLabel: "Disable",
          action: async () => {
            await api.updateDownloadClient(client.id, { enabled: false });
          },
        }),
      `Couldn't disable ${client.name}.`,
    );

  const remove = (client: DownloadClientView) =>
    write(
      client.id,
      () =>
        confirm({
          title: `Delete ${client.name}?`,
          description: "cider stops sending downloads to this client. This can't be undone.",
          confirmLabel: "Delete",
          action: () => api.deleteDownloadClient(client.id),
          returnFocus: (deleted) => (deleted ? addButton.current : null),
        }),
      `Couldn't delete ${client.name}.`,
    );

  return { test, isTesting, note, enable, disable, remove, dialog };
}
