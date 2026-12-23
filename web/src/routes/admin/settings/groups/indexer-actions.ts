import type { RefObject } from "react";
import { toast } from "sonner";

import { api } from "@/lib/api";
import type { IndexerView } from "@/lib/api";
import { useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { useConnectionsChanged } from "@/hooks/useConnectionsChanged";
import { useConnectionTests } from "./connection-test";

export type IndexerActions = ReturnType<typeof useIndexerActions>;

/**
 * What an indexer's row does: test it, disable or enable it at once with an Undo, and
 * delete it after a confirm, which leaves the focus on `addButton`. The caller renders `dialog`.
 */
export function useIndexerActions(addButton: RefObject<HTMLButtonElement | null>) {
  const { confirm, dialog } = useConfirmDialog();
  const refresh = useConnectionsChanged();
  const { test, isTesting, note, write } = useConnectionTests<IndexerView>({
    run: (indexer) => api.testIndexer(indexer.id),
    refresh,
    passed: (indexer) =>
      indexer.sit_out === null
        ? `${indexer.name} answered`
        : `${indexer.name} answered and is back in searches`,
  });

  const setEnabled = (
    indexer: IndexerView,
    { enabled, undoable }: { enabled: boolean; undoable: boolean },
  ): Promise<void> =>
    write(
      indexer.id,
      async () => {
        await api.updateIndexer(indexer.id, { enabled });
        if (undoable) {
          toast(`${indexer.name} ${enabled ? "enabled" : "disabled"}`, {
            action: {
              label: "Undo",
              // Fire-and-forget is safe: setEnabled shows every failure under the row.
              onClick: () => void setEnabled(indexer, { enabled: !enabled, undoable: false }),
            },
          });
        }
      },
      `Couldn't ${enabled ? "enable" : "disable"} ${indexer.name}.`,
    );

  const toggleEnabled = (indexer: IndexerView) =>
    setEnabled(indexer, { enabled: !indexer.enabled, undoable: true });

  const remove = (indexer: IndexerView) =>
    write(
      indexer.id,
      () =>
        confirm({
          title: `Delete ${indexer.name}?`,
          description: "cider stops searching this indexer. This can't be undone.",
          confirmLabel: "Delete",
          action: () => api.deleteIndexer(indexer.id),
          returnFocus: (deleted) =>
            deleted ? (addButton.current ?? document.getElementById("indexers")) : null,
        }),
      `Couldn't delete ${indexer.name}.`,
      { clearFirst: false },
    );

  return { test, isTesting, note, toggleEnabled, remove, dialog };
}
