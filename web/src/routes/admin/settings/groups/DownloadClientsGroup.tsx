import { useId, useRef, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { DropdownMenu as DropdownMenuPrimitive } from "radix-ui";
import { ChevronDown, Download, Plus, Power, PowerOff, RadioTower, Trash2 } from "lucide-react";

import { api } from "@/lib/api";
import type { DownloadClientView } from "@/lib/api";
import {
  CLIENT_PROTOCOLS,
  clientFacts,
  clientSince,
  hostOf,
  isSoulseek,
  isUnhealthy,
  type ClientProtocol,
} from "@/lib/connections";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { clientChip } from "@/lib/status";
import {
  DOWNLOAD_CLIENT_FORMS,
  type DownloadClientKind,
} from "@/components/blocks/connection-editor-schema";
import { useFocusOnClose } from "@/components/blocks/connection-editor";
import { NewConnectionPane } from "@/components/blocks/connection-pane";
import { ConnectionRow } from "@/components/blocks/connection-row";
import { DownloadClientPane } from "@/components/blocks/download-client-editor";
import { useDownloadClientEditor } from "@/components/blocks/download-client-editor-state";
import { QueryBand } from "@/components/blocks/query-band";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";
import { useLayout } from "@/hooks/useLayout";
import { useConnectionTests, useMenuTriggers } from "./connection-test";

function ProtocolItems({
  protocol,
  added,
  onAdd,
}: {
  protocol: ClientProtocol;
  added: ReadonlySet<string>;
  onAdd: (kind: DownloadClientKind) => void;
}) {
  const labelId = useId();
  return (
    <DropdownMenuPrimitive.Group aria-labelledby={labelId}>
      <DropdownMenuPrimitive.Label
        id={labelId}
        className="px-2.5 pt-2 pb-1 text-caption text-muted-foreground"
      >
        {protocol.label}
      </DropdownMenuPrimitive.Label>
      {protocol.clients.map(({ kind, name }) => (
        <DropdownMenuItem
          key={kind}
          disabled={added.has(kind)}
          onSelect={() => onAdd(kind)}
          className="justify-between"
        >
          {name}
          {added.has(kind) ? (
            <span className="text-caption text-muted-foreground">Added</span>
          ) : null}
        </DropdownMenuItem>
      ))}
    </DropdownMenuPrimitive.Group>
  );
}

function AddClientMenu({
  trigger,
  added,
  onAdd,
}: {
  trigger: ReactNode;
  added: ReadonlySet<string>;
  onAdd: (kind: DownloadClientKind) => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>{trigger}</DropdownMenuTrigger>
      <DropdownMenuContent>
        {CLIENT_PROTOCOLS.map((protocol) => (
          <ProtocolItems key={protocol.label} protocol={protocol} added={added} onAdd={onAdd} />
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function clientDetail(client: DownloadClientView): ReactNode {
  return (
    <>
      {isSoulseek(client) ? "Soulseek · " : null}
      <span className="font-mono">{hostOf(client.url)}</span>
      {clientFacts(client).map((fact) => ` · ${fact}`)}
    </>
  );
}

/**
 * Settings › Downloading › Download clients: one row per client with how it
 * answers, where it is and since when it is silent; Edit opens its fields in
 * place, and a menu holds Test, Disable or Enable, and Delete. Add client offers each
 * client by protocol, those already added marked, and opens the new client's
 * pane at the card's foot.
 */
export function DownloadClientsGroup() {
  const layout = useLayout();
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const menuTriggers = useMenuTriggers();
  const addButton = useRef<HTMLButtonElement>(null);

  const clients = useQuery(queries.downloadClients());
  const refresh = () => queryClient.invalidateQueries({ queryKey: queryKeys.downloadClients() });
  const editor = useDownloadClientEditor({
    guardId: "downloading.download-clients",
    listed: clients.data,
  });
  const tests = useConnectionTests<DownloadClientView>({
    run: (client) => api.testDownloadClient(client.id),
    refresh,
    passed: (client) => `${client.name} answered`,
  });

  const enable = (client: DownloadClientView) =>
    tests.write(
      client.id,
      () => api.updateDownloadClient(client.id, { enabled: true }),
      `Couldn't enable ${client.name}.`,
    );

  const disable = (client: DownloadClientView) =>
    tests.write(
      client.id,
      () =>
        confirm({
          title: `Disable ${client.name}?`,
          description: "cider stops sending downloads to this client until you enable it again.",
          confirmLabel: "Disable",
          action: async () => {
            await api.updateDownloadClient(client.id, { enabled: false });
          },
          returnFocus: () => menuTriggers.get(client.id),
        }),
      `Couldn't disable ${client.name}.`,
    );

  const remove = (client: DownloadClientView) =>
    tests.write(
      client.id,
      () =>
        confirm({
          title: `Delete ${client.name}?`,
          description: "cider stops sending downloads to this client. This can't be undone.",
          confirmLabel: "Delete",
          action: () => api.deleteDownloadClient(client.id),
          returnFocus: (deleted) => (deleted ? addButton.current : menuTriggers.get(client.id)),
        }),
      `Couldn't delete ${client.name}.`,
    );

  const handleAdd = (kind: DownloadClientKind) => editor.open({ seed: kind });
  const added = new Set((clients.data ?? []).map((client) => client.kind));
  const desktopAdd = (
    <AddClientMenu
      added={added}
      onAdd={handleAdd}
      trigger={
        <Button ref={addButton} variant="outline" className={DESKTOP_ROW_ACTION}>
          <Plus aria-hidden />
          Add client
          <ChevronDown aria-hidden />
        </Button>
      }
    />
  );
  const newKind = editor.target?.stored === undefined ? editor.target?.seed : undefined;
  const adding = editor.target !== null && editor.target.stored === undefined;
  useFocusOnClose(adding, addButton);

  return (
    <SettingsGroup
      anchor="download-clients"
      title="Download clients"
      description={layout === "desktop" ? "Where cider sends what it grabs." : undefined}
      drawn
      {...(clients.data === undefined ? {} : { count: clients.data.length })}
      {...(layout === "desktop" ? { actions: desktopAdd } : {})}
    >
      <QueryBand
        query={clients}
        title="Couldn't load the download clients"
        loading={<Skeleton aria-hidden className="h-16 w-full rounded-lg" />}
        fallbackMessage="The download clients could not be read."
      >
        {(list) => (
          <div className={SETTINGS_CARD}>
            {list.length === 0 && layout === "desktop" && !adding ? (
              <p className="px-4 py-5 text-body text-muted-foreground">
                No download clients yet. Add one so cider can download what it finds.
              </p>
            ) : null}
            {list.map((client) => {
              const open = editor.isOpen(client.id);
              return (
                <ConnectionRow
                  key={client.id}
                  icon={isSoulseek(client) ? RadioTower : Download}
                  name={client.name}
                  chip={clientChip(client)}
                  reason={client.enabled && isUnhealthy(client) ? client.last_error : null}
                  detail={clientDetail(client)}
                  phoneDetail={
                    clientSince(client) ?? (isSoulseek(client) ? "Soulseek" : hostOf(client.url))
                  }
                  // Fire-and-forget is safe: the test shows every outcome itself.
                  onTest={() => void tests.test(client)}
                  testPending={tests.isTesting(client.id)}
                  menuTriggerRef={menuTriggers.ref(client.id)}
                  open={open}
                  onEdit={open ? editor.requestClose : () => editor.open({ stored: client })}
                  pane={<DownloadClientPane editor={editor} />}
                  actions={[
                    client.enabled
                      ? {
                          id: "disable",
                          label: "Disable",
                          icon: PowerOff,
                          // Fire-and-forget is safe: a refused disable stays in its dialog, and one
                          // whose dialog another confirm replaced shows under the row.
                          onSelect: () => void disable(client),
                        }
                      : {
                          id: "enable",
                          label: "Enable",
                          icon: Power,
                          // Fire-and-forget is safe: enable shows every failure under the row.
                          onSelect: () => void enable(client),
                        },
                    {
                      id: "delete",
                      label: "Delete",
                      icon: Trash2,
                      destructive: true,
                      // Fire-and-forget is safe: a refused delete stays in its dialog, and one
                      // whose dialog another confirm replaced shows under the row.
                      onSelect: () => void remove(client),
                    },
                  ]}
                  note={tests.note(client.id)}
                />
              );
            })}
            {adding ? (
              <NewConnectionPane
                title={`New ${newKind === undefined ? "download client" : DOWNLOAD_CLIENT_FORMS[newKind].label}`}
              >
                <DownloadClientPane editor={editor} />
              </NewConnectionPane>
            ) : null}
            {layout === "phone" ? (
              <AddClientMenu
                added={added}
                onAdd={handleAdd}
                trigger={
                  <button
                    ref={addButton}
                    type="button"
                    className="flex min-h-14 w-full items-center px-4 py-2.5 text-left text-body-m font-medium text-link outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
                  >
                    Add client
                  </button>
                }
              />
            ) : null}
          </div>
        )}
      </QueryBand>
      {editor.discardDialog}
      {dialog}
    </SettingsGroup>
  );
}
