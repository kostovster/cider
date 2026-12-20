import { useEffect, useRef } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useLocation } from "react-router";
import { toast } from "sonner";
import { Plus, Power, PowerOff, RadioTower, Rss, Trash2 } from "lucide-react";

import { api } from "@/lib/api";
import type { IndexerView } from "@/lib/api";
import {
  hostOf,
  indexerFix,
  indexerPhoneUsage,
  indexerUsage,
  isSoulseek,
  sitOutLine,
  sitOutReason,
} from "@/lib/connections";
import { formatCount } from "@/lib/format";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { DISABLED, healthChip, sitOutChip } from "@/lib/status";
import { useFocusOnClose } from "@/components/blocks/connection-editor";
import { NewConnectionPane } from "@/components/blocks/connection-pane";
import { ConnectionRow } from "@/components/blocks/connection-row";
import { RowSection } from "@/components/blocks/edit-pane";
import { IndexerPane } from "@/components/blocks/indexer-editor";
import {
  useIndexerEditor,
  type IndexerEditorState,
} from "@/components/blocks/indexer-editor-state";
import { QueryBand } from "@/components/blocks/query-band";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useLayout } from "@/hooks/useLayout";
import { PhoneHeaderAction } from "@/routes/admin/settings/phone-header-action";
import { useConnectionTests, useMenuTriggers } from "./connection-test";

function chipOf(indexer: IndexerView) {
  if (!indexer.enabled) {
    return DISABLED;
  }
  return indexer.sit_out === null ? healthChip(indexer.health) : sitOutChip(indexer.sit_out.cause);
}

function sitsOut(indexer: IndexerView): indexer is IndexerView & {
  sit_out: NonNullable<IndexerView["sit_out"]>;
} {
  return indexer.enabled && indexer.sit_out !== null;
}

function detailOf(indexer: IndexerView) {
  if (sitsOut(indexer)) {
    return sitOutLine(indexer, indexer.sit_out);
  }
  if (isSoulseek(indexer)) {
    return (
      <>
        {"Soulseek · "}
        <span className="font-mono">{hostOf(indexer.url)}</span>
        {` · ${formatCount(indexer.imported_count)} imported`}
      </>
    );
  }
  return indexerUsage(indexer);
}

function phoneDetailOf(indexer: IndexerView): string {
  if (sitsOut(indexer)) {
    return sitOutLine(indexer, indexer.sit_out);
  }
  return isSoulseek(indexer)
    ? `Soulseek · ${formatCount(indexer.imported_count)} imported`
    : indexerPhoneUsage(indexer);
}

// The pane opens only once the list has loaded, so a link that lands first still opens it.
function useOpenSoulseekOnAnchor(
  editor: IndexerEditorState,
  indexers: readonly IndexerView[] | undefined,
) {
  const location = useLocation();
  const handled = useRef<string | null>(null);
  useEffect(() => {
    if (location.hash !== "#soulseek" || handled.current === location.key) {
      return;
    }
    const slskd = indexers?.find(isSoulseek);
    if (slskd === undefined) {
      return;
    }
    handled.current = location.key;
    if (!editor.isOpen(slskd.id)) {
      editor.open({ stored: slskd });
    }
  }, [location.hash, location.key, indexers, editor]);
}

/**
 * Settings › Sources › Indexers: one card of every indexer, slskd last under its
 * own `soulseek` anchor. Each row carries its health or why it sits out, its
 * fix while a test can readmit it, Edit, which opens its fields in place, and a
 * menu of Test, Disable or Enable with Undo, and Delete. Add indexer opens a
 * new indexer's pane at the card's foot.
 */
export function IndexersGroup() {
  const layout = useLayout();
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const menuTriggers = useMenuTriggers();
  const addButton = useRef<HTMLButtonElement>(null);

  const indexers = useQuery(queries.indexers());
  const refresh = () => queryClient.invalidateQueries({ queryKey: queryKeys.indexers() });
  const editor = useIndexerEditor({
    listed: indexers.data,
    guardId: (target) =>
      target?.stored !== undefined && isSoulseek(target.stored)
        ? "sources.soulseek"
        : "sources.indexers",
  });
  useOpenSoulseekOnAnchor(editor, indexers.data);
  const tests = useConnectionTests<IndexerView>({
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
    tests.write(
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

  const remove = (indexer: IndexerView) =>
    tests.write(
      indexer.id,
      () =>
        confirm({
          title: `Delete ${indexer.name}?`,
          description: "cider stops searching this indexer. This can't be undone.",
          confirmLabel: "Delete",
          action: () => api.deleteIndexer(indexer.id),
          returnFocus: (deleted) =>
            deleted
              ? (addButton.current ?? document.getElementById("indexers"))
              : menuTriggers.get(indexer.id),
        }),
      `Couldn't delete ${indexer.name}.`,
      { clearFirst: false },
    );

  const handleAdd = () => editor.open({ seed: "new" });
  useFocusOnClose(editor.target?.seed === "new", addButton);
  const add =
    layout === "desktop" ? (
      <Button ref={addButton} variant="outline" className={DESKTOP_ROW_ACTION} onClick={handleAdd}>
        <Plus aria-hidden />
        Add indexer
      </Button>
    ) : (
      <PhoneHeaderAction>
        <Button
          ref={addButton}
          variant="ghost"
          size="icon"
          className="size-11 text-link"
          aria-label="Add indexer"
          onClick={handleAdd}
        >
          <Plus aria-hidden className="size-6" />
        </Button>
      </PhoneHeaderAction>
    );

  const row = (indexer: IndexerView) => {
    const reason = sitsOut(indexer) ? sitOutReason(indexer.sit_out) : null;
    const open = editor.isOpen(indexer.id);
    return (
      <ConnectionRow
        key={indexer.id}
        icon={isSoulseek(indexer) ? RadioTower : Rss}
        name={indexer.name}
        chip={chipOf(indexer)}
        reason={reason?.text}
        reasonTone={reason?.tone}
        detail={detailOf(indexer)}
        phoneDetail={phoneDetailOf(indexer)}
        fix={indexerFix(indexer)}
        // Fire-and-forget is safe: the test shows every outcome itself.
        onTest={() => void tests.test(indexer)}
        testPending={tests.isTesting(indexer.id)}
        menuTriggerRef={menuTriggers.ref(indexer.id)}
        open={open}
        onEdit={open ? editor.requestClose : () => editor.open({ stored: indexer })}
        pane={<IndexerPane editor={editor} satOut={indexer.sit_out !== null} />}
        actions={[
          {
            id: indexer.enabled ? "disable" : "enable",
            label: indexer.enabled ? "Disable" : "Enable",
            icon: indexer.enabled ? PowerOff : Power,
            // Fire-and-forget is safe: setEnabled shows every failure under the row.
            onSelect: () => void setEnabled(indexer, { enabled: !indexer.enabled, undoable: true }),
          },
          {
            id: "delete",
            label: "Delete",
            icon: Trash2,
            destructive: true,
            // Fire-and-forget is safe: a refused delete stays in its dialog, and one whose
            // dialog another confirm replaced shows under the row.
            onSelect: () => void remove(indexer),
          },
        ]}
        note={tests.note(indexer.id)}
      />
    );
  };

  return (
    <SettingsGroup
      anchor="indexers"
      title="Indexers"
      description={layout === "desktop" ? "Where cider looks for releases." : undefined}
      drawn
      {...(indexers.data === undefined ? {} : { count: indexers.data.length })}
      {...(layout === "desktop" ? { actions: add } : {})}
    >
      {layout === "phone" ? add : null}
      <QueryBand
        query={indexers}
        title="Couldn't load the indexers"
        loading={<Skeleton aria-hidden className="h-16 w-full rounded-lg" />}
        fallbackMessage="The indexers could not be read."
      >
        {(all) => {
          const others = all.filter((indexer) => !isSoulseek(indexer));
          const slskd = all.filter(isSoulseek);
          const adding = editor.target?.seed === "new";
          return (
            <div className={SETTINGS_CARD}>
              {all.length === 0 && !adding ? (
                <p className="px-4 py-5 text-body-m text-muted-foreground lg:text-body">
                  No indexers yet.
                </p>
              ) : null}
              {others.map(row)}
              {slskd.length === 0 ? null : (
                <RowSection anchor="soulseek" title="Soulseek">
                  <div className="[&>*+*]:border-t [&>*+*]:border-border">{slskd.map(row)}</div>
                </RowSection>
              )}
              {adding ? (
                <NewConnectionPane title="New indexer">
                  <IndexerPane editor={editor} />
                </NewConnectionPane>
              ) : null}
            </div>
          );
        }}
      </QueryBand>
      {indexers.data?.some(isSoulseek) === true ? null : (
        // The anchor stays on the page with no slskd row to hold it (or no list yet).
        <RowSection anchor="soulseek" title="Soulseek">
          {null}
        </RowSection>
      )}
      {editor.discardDialog}
      {dialog}
    </SettingsGroup>
  );
}
