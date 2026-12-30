import { queryOptions, useQueries, useQuery } from "@tanstack/react-query";
import { Captions, Download, RadioTower, Rss, Send, Tv, type LucideIcon } from "lucide-react";

import { api } from "@/lib/api";
import type { WebhooksSettingsView } from "@/lib/api";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { isSoulseek } from "@/lib/connections";
import { counted, formatList } from "@/lib/format";
import { localNetworkConnections, type LocalConnection } from "@/lib/private-address";
import { cn, unreachable } from "@/lib/utils";
import { writeAllowPrivate } from "@/hooks/useAllowHomeNetwork";
import { useAutosaveSwitch, type AutosaveSwitchState } from "@/hooks/useAutosaveSwitch";
import { useLayout } from "@/hooks/useLayout";
import { QueryBand, type BandQuery } from "@/components/blocks/query-band";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { SwitchSaveStatus } from "@/components/blocks/settings-switch-row";
import { ErrorState } from "@/components/primitives/error-state";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";

const SWITCH_ID = "allow-local-network";
const LABEL = "Allow local-network addresses";
const WHAT_IT_ALLOWS = "Lets your connections reach this machine and your home network.";
const CAPTION = "Cloud-metadata addresses stay blocked either way.";

const ALLOW_CONFIRM = {
  title: "Allow local-network addresses?",
  description:
    "Indexers, download clients, Plex, Jellyfin and the subtitle models will be able to reach private and loopback addresses (192.168.x.x, 10.x.x.x, localhost); webhooks your network, but not this machine. Only turn this on if those services run on your own network.",
  confirmLabel: "Allow",
};

const BLOCK_TITLE = "Block local-network addresses?";
const BLOCK_GENERIC =
  "Services on your own network (for example qBittorrent or Plex at 192.168.x.x) will become unreachable.";

const REACH_WORD: Readonly<Record<LocalConnection["reach"], string>> = {
  machine: "This machine",
  network: "Your network",
};

const LIST_NAMES = [
  "the indexers",
  "the download clients",
  "the Plex settings",
  "the Jellyfin settings",
  "the subtitle settings",
  "the webhooks",
] as const;

function blockConfirm(connections: readonly LocalConnection[] | undefined) {
  if (connections === undefined || connections.length === 0) {
    return { title: BLOCK_TITLE, description: BLOCK_GENERIC, confirmLabel: "Block" };
  }
  const count = (kind: LocalConnection["kind"]) =>
    connections.filter((connection) => connection.kind === kind).length;
  const parts = [
    count("indexer") > 0 ? counted(count("indexer"), "indexer") : null,
    count("download-client") > 0 ? counted(count("download-client"), "download client") : null,
    ...connections.flatMap((connection) => (connection.kind === "slskd" ? [connection.name] : [])),
    count("plex") > 0 ? "Plex" : null,
    count("jellyfin") > 0 ? "Jellyfin" : null,
    count("models") > 0 ? "the subtitle models" : null,
    count("webhook") > 0 ? counted(count("webhook"), "webhook") : null,
  ].filter((part) => part !== null);
  const total = connections.length;
  // "At least": a hostname that resolves to a private address is not listed.
  return {
    title: BLOCK_TITLE,
    description: `At least ${total} of your connections ${total === 1 ? "uses" : "use"} local-network addresses and will stop working: ${parts.join(", ")}. Health checks will turn red until you allow them again.`,
    confirmLabel: "Block",
  };
}

function useLocalConnections(): BandQuery<LocalConnection[]> & { unread: string } {
  return useQueries({
    queries: [
      queries.indexers(),
      queries.downloadClients(),
      queries.plexSettings(),
      queries.jellyfinSettings(),
      queries.subtitleSettings(),
      queryOptions({
        queryKey: queryKeys.webhooks(),
        queryFn: ({ signal }) => api.listWebhooks(signal),
      }),
    ],
    combine: ([indexers, downloadClients, plex, jellyfin, subtitles, webhooks]) => {
      const all = [indexers, downloadClients, plex, jellyfin, subtitles, webhooks];
      const failed = all.filter((query) => query.isError);
      const unread = formatList(LIST_NAMES.filter((_, index) => all[index]?.isError ?? false));
      return {
        data:
          indexers.data &&
          downloadClients.data &&
          plex.data &&
          jellyfin.data &&
          subtitles.data &&
          webhooks.data
            ? localNetworkConnections({
                indexers: indexers.data,
                downloadClients: downloadClients.data,
                plexUrl: plex.data.url ?? null,
                jellyfinUrl: jellyfin.data.url ?? null,
                modelsUrl: subtitles.data.url ?? null,
                webhooks: webhooks.data,
              })
            : undefined,
        isPending: all.some((query) => query.isPending),
        // Not an ApiError, so the band shows the lists that failed, not one server message.
        error:
          failed.length === 0
            ? null
            : new AggregateError(
                failed.map((query) => query.error),
                `Couldn't read ${unread}`,
              ),
        unread,
        refetch: () => Promise.all(failed.map((query) => query.refetch())),
      };
    },
  });
}

function connectionIcon(connection: LocalConnection): LucideIcon {
  switch (connection.kind) {
    case "indexer":
      return isSoulseek({ kind: connection.backend }) ? RadioTower : Rss;
    case "slskd":
      return RadioTower;
    case "download-client":
      return Download;
    case "plex":
    case "jellyfin":
      return Tv;
    case "models":
      return Captions;
    case "webhook":
      return Send;
    default:
      return unreachable(connection, `unknown connection ${JSON.stringify(connection)}`);
  }
}

function connectionName(connection: LocalConnection): string {
  switch (connection.kind) {
    case "plex":
      return "Plex";
    case "jellyfin":
      return "Jellyfin";
    case "models":
      return "Subtitle models";
    case "webhook":
      return `Webhook ${connection.name}`;
    case "indexer":
    case "slskd":
    case "download-client":
      return connection.name;
    default:
      return unreachable(connection, `unknown connection ${JSON.stringify(connection)}`);
  }
}

function connectionRole(connection: LocalConnection): string | null {
  switch (connection.kind) {
    case "indexer":
      return "Source";
    case "slskd":
      return "Source and download client";
    case "download-client":
      return "Download client";
    case "plex":
    case "jellyfin":
    case "models":
    case "webhook":
      return null;
    default:
      return unreachable(connection, `unknown connection ${JSON.stringify(connection)}`);
  }
}

function listPurpose(allowed: boolean): string {
  return allowed ? "Turned off, these stop working." : "While it is off, these cannot work.";
}

function SwitchControl({ state }: { state: AutosaveSwitchState }) {
  return (
    <Switch
      id={SWITCH_ID}
      checked={state.checked ?? false}
      disabled={state.disabled}
      onCheckedChange={state.onCheckedChange}
      aria-describedby={`${SWITCH_ID}-description`}
    />
  );
}

function WhatItAllows() {
  return (
    <p id={`${SWITCH_ID}-description`} className="text-small text-muted-foreground">
      {WHAT_IT_ALLOWS}
    </p>
  );
}

function PolicyCardDesktop({ state }: { state: AutosaveSwitchState }) {
  return (
    <div className={SETTINGS_CARD}>
      <div className="flex items-center justify-between gap-4 px-4 py-3">
        <div className="flex min-w-0 flex-col gap-0.5">
          <label htmlFor={SWITCH_ID} className="text-body font-medium">
            {LABEL}
          </label>
          <WhatItAllows />
          <SwitchSaveStatus state={state} className="text-small empty:sr-only" />
        </div>
        <div className="shrink-0">
          <SwitchControl state={state} />
        </div>
      </div>
      {state.confirmDialog}
    </div>
  );
}

function PolicyCardPhone({ state }: { state: AutosaveSwitchState }) {
  return (
    <div className={SETTINGS_CARD}>
      <div className="flex min-h-14 items-center gap-3 pr-4">
        <label
          htmlFor={SWITCH_ID}
          className="flex min-h-14 min-w-0 flex-1 items-center py-2 pl-4 text-body-m font-medium"
        >
          {LABEL}
        </label>
        <SwitchControl state={state} />
      </div>
      <div className="flex flex-col gap-2 px-4 pb-3">
        <WhatItAllows />
        <SwitchSaveStatus state={state} className="text-small empty:sr-only" />
      </div>
      {state.confirmDialog}
    </div>
  );
}

function ConnectionRow({ connection }: { connection: LocalConnection }) {
  const role = connectionRole(connection);
  return (
    <SettingsRow
      leading={<RowTile icon={connectionIcon(connection)} />}
      title={connectionName(connection)}
      detail={
        <span className="whitespace-normal">
          {role === null ? null : `${role} · `}
          <span className="font-mono wrap-anywhere">{connection.address}</span>
        </span>
      }
      actions={
        <span className="text-small text-muted-foreground">{REACH_WORD[connection.reach]}</span>
      }
    />
  );
}

function ConnectionsList({
  connections,
  allowed,
}: {
  connections: readonly LocalConnection[];
  allowed: boolean;
}) {
  const desktop = useLayout() === "desktop";
  if (connections.length === 0) {
    return null;
  }
  return (
    <section aria-labelledby="local-network-connections" className="flex flex-col gap-2 lg:gap-3">
      <div className={desktop ? "mt-4" : "mt-3"}>
        <h3
          id="local-network-connections"
          className={cn(
            "flex items-center font-semibold",
            desktop
              ? "min-h-7 text-subsection"
              : "min-h-6 justify-between text-small text-muted-foreground",
          )}
        >
          Connections that use it{" "}
          <span
            className={cn("font-medium text-muted-foreground", desktop ? "ml-2" : "text-caption")}
          >
            {connections.length}
          </span>
        </h3>
        <p className="text-small text-muted-foreground">{listPurpose(allowed)}</p>
      </div>
      <ul role="list" className={SETTINGS_CARD}>
        {connections.map((connection) => (
          <li key={`${connection.kind}-${connectionName(connection)}-${connection.address}`}>
            <ConnectionRow connection={connection} />
          </li>
        ))}
      </ul>
    </section>
  );
}

function useLocalNetworkSwitch(connections: readonly LocalConnection[] | undefined) {
  return useAutosaveSwitch<WebhooksSettingsView>({
    id: SWITCH_ID,
    label: LABEL,
    rowKey: queryKeys.webhooksSettings(),
    read: (settings) => settings.allow_private,
    persist: {
      kind: "whole-row",
      fetchFresh: () => api.getWebhooksSettings(),
      write: writeAllowPrivate,
    },
    confirm: {
      enable: ALLOW_CONFIRM,
      disable: () => Promise.resolve(blockConfirm(connections)),
    },
  });
}

/**
 * The local-network switch, confirmed in both directions, with the configured
 * connections that use a local-network address listed under it.
 */
export function LocalNetworkGroup() {
  const desktop = useLayout() === "desktop";
  const row = useQuery(queries.webhooksSettings());
  const connections = useLocalConnections();
  const state = useLocalNetworkSwitch(connections.data);
  const PolicyCard = desktop ? PolicyCardDesktop : PolicyCardPhone;

  return (
    <div className="flex flex-col gap-3 lg:gap-4">
      {row.isLoadingError ? (
        <ErrorState
          message="Couldn't load the network settings."
          // refetch never rejects; a failure renders this error state again.
          onRetry={() => void row.refetch()}
        />
      ) : (
        <PolicyCard state={state} />
      )}
      <QueryBand
        query={connections}
        loading={<Skeleton aria-hidden className="h-16 w-full rounded-lg" />}
        title="Couldn't read your connections"
        fallbackMessage={`Couldn't read ${connections.unread}.`}
      >
        {(list) => <ConnectionsList connections={list} allowed={state.checked ?? true} />}
      </QueryBand>
      <p className="text-small text-muted-foreground">{CAPTION}</p>
    </div>
  );
}
