import type { ReactNode } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useHome } from "@/hooks/useHome";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useMe } from "@/hooks/useMe";
import { api, type IndexerView } from "@/lib/api";
import { isBenched } from "@/lib/connections";
import { formatRole } from "@/lib/format";
import { runProbe } from "@/lib/normalizeProbe";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { UserAvatar } from "@/routes/admin/shell/user-block";
import { settingsSection, type SettingsSectionId } from "@/routes/admin/settings/sections";
import {
  accessLines,
  downloadingLines,
  libraryLines,
  mediaServerLines,
  networkLines,
  qualityLines,
  sourcesLines,
  type HealthLine,
  type SectionLines,
} from "@/routes/admin/settings/sections/index-lines";

interface Read {
  readonly isPending: boolean;
  readonly isError: boolean;
  readonly refetch: () => unknown;
}

function Line({ line }: { line: HealthLine }) {
  const facts = line.facts.join(" · ");
  return (
    <>
      {line.lead ? <StatusChip variant="inline" status={line.lead} /> : null}
      {line.lead && facts !== "" ? " · " : null}
      {facts}
    </>
  );
}

function SectionRow({
  id,
  reads,
  lines,
  fix,
  error,
}: {
  id: SettingsSectionId;
  reads: readonly Read[];
  lines: SectionLines | undefined;
  fix?: ReactNode;
  error?: ReactNode;
}) {
  const layout = useLayout();
  const section = settingsSection(id);
  const failed = reads.some((read) => read.isError);
  const retry = (
    <Button
      variant="outline"
      className={layout === "desktop" ? DESKTOP_ROW_ACTION : "h-11 px-3 text-body"}
      onClick={() => {
        for (const read of reads) {
          if (read.isError) {
            // refetch never rejects; a failure lands back in this row.
            void read.refetch();
          }
        }
      }}
    >
      Retry
    </Button>
  );
  const detail = failed ? (
    <span className="text-status-failed">Couldn't read this section</span>
  ) : lines === undefined ? (
    <Skeleton aria-hidden className="mt-1 h-4 w-48" />
  ) : (
    <Line line={lines[layout]} />
  );
  return (
    <SettingsRow
      leading={<RowTile icon={section.icon} />}
      title={section.label}
      detail={detail}
      to={section.path}
      actions={failed ? retry : layout === "desktop" ? fix : undefined}
      error={error}
    />
  );
}

// A benched source's fix is a test search, which readmits it once it answers.
function SourcesRow() {
  const queryClient = useQueryClient();
  const indexers = useQuery(queries.indexers());
  const test = useMutation({
    mutationFn: (source: IndexerView) => runProbe(() => api.testIndexer(source.id)),
    onSuccess: (probe, source) => {
      if (probe.ok) {
        toast.success(`${source.name} answered and is back in searches`);
      }
    },
    onSettled: () => {
      // The probe stores the source's health whatever it found.
      void queryClient.invalidateQueries({ queryKey: queryKeys.home() });
      void queryClient.invalidateQueries({ queryKey: queryKeys.indexers() });
    },
  });
  const benched = indexers.data?.find(isBenched);
  const probe = test.data;
  const tested = test.variables?.name ?? "";
  const fix =
    benched === undefined ? undefined : (
      <Button
        variant="outline"
        className={DESKTOP_ROW_ACTION}
        disabled={test.isPending}
        onClick={() => test.mutate(benched)}
      >
        {test.isPending ? `Testing ${benched.name}…` : `Test ${benched.name}`}
      </Button>
    );
  const error =
    probe !== undefined && !probe.ok ? (
      <p role="alert" className="mt-1 text-small text-status-failed">
        {`${tested} still fails: ${probe.detail ?? probe.message}`}
      </p>
    ) : undefined;
  return (
    <SectionRow
      id="sources"
      reads={[indexers]}
      lines={indexers.data ? sourcesLines(indexers.data) : undefined}
      fix={fix}
      error={error}
    />
  );
}

function DownloadingRow() {
  const clients = useQuery(queries.downloadClients());
  const blocklist = useQuery(queries.blocklist());
  const lines =
    clients.data && blocklist.data
      ? downloadingLines({ clients: clients.data, blocked: blocklist.data.length })
      : undefined;
  return <SectionRow id="downloading" reads={[clients, blocklist]} lines={lines} />;
}

function LibraryRow() {
  const home = useHome();
  const roots = useQuery(queries.rootFolders());
  const lines =
    home.data && roots.data
      ? libraryLines({
          unavailable: home.data.attention.hardlinks_unavailable,
          roots: roots.data,
          freeBytes: home.data.library.free_bytes,
        })
      : undefined;
  return <SectionRow id="library" reads={[home, roots]} lines={lines} />;
}

function MediaServersRow() {
  const plex = useQuery(queries.plexSettings());
  const jellyfin = useQuery(queries.jellyfinSettings());
  const metadata = useQuery(queries.metadataSettings());
  const lines =
    plex.data && jellyfin.data && metadata.data
      ? mediaServerLines({ plex: plex.data, jellyfin: jellyfin.data, metadata: metadata.data })
      : undefined;
  return <SectionRow id="plex" reads={[plex, jellyfin, metadata]} lines={lines} />;
}

function QualityRow() {
  const quality = useQuery(queries.qualityProfiles());
  const metadata = useQuery(queries.metadataProfiles());
  const lines =
    quality.data && metadata.data
      ? qualityLines({
          qualityProfiles: quality.data.length,
          metadataProfiles: metadata.data.length,
        })
      : undefined;
  return <SectionRow id="quality" reads={[quality, metadata]} lines={lines} />;
}

function AccessRow() {
  const users = useQuery(queries.users());
  return (
    <SectionRow
      id="access"
      reads={[users]}
      lines={users.data ? accessLines(users.data) : undefined}
    />
  );
}

function NetworkRow() {
  const webhooks = useQuery(queries.webhooksSettings());
  return (
    <SectionRow
      id="network"
      reads={[webhooks]}
      lines={webhooks.data ? networkLines(webhooks.data.allow_private) : undefined}
    />
  );
}

function AccountCard() {
  const user = useMe().data?.user;
  const account = settingsSection("account");
  return (
    <div className={SETTINGS_CARD}>
      <SettingsRow
        className="max-lg:min-h-18"
        leading={<UserAvatar className="size-12 text-subsection lg:size-10 lg:text-body" />}
        title={user?.username ?? ""}
        detail={`${user ? formatRole(user.role) : ""} · Account and sessions`}
        to={account.path}
      />
    </div>
  );
}

function VersionLine() {
  const version = useQuery({
    queryKey: queryKeys.version(),
    queryFn: ({ signal }) => api.getVersion(signal),
    staleTime: Infinity,
  });
  if (version.isError) {
    return <p className="text-small text-status-failed lg:-mt-2">The version could not be read.</p>;
  }
  return version.data ? (
    <p className="text-small text-muted-foreground lg:-mt-2">cider {version.data.version}</p>
  ) : null;
}

const ROWS: Readonly<Record<Exclude<SettingsSectionId, "account">, () => ReactNode>> = {
  sources: SourcesRow,
  downloading: DownloadingRow,
  library: LibraryRow,
  plex: MediaServersRow,
  quality: QualityRow,
  access: AccessRow,
  network: NetworkRow,
};

// The phone groups the sections as iOS Settings does: what feeds the library, then the rest.
const GROUPS: Readonly<Record<Layout, readonly (readonly (keyof typeof ROWS)[])[]>> = {
  desktop: [["sources", "downloading", "library", "plex", "quality", "access", "network"]],
  phone: [
    ["sources", "downloading", "library", "plex"],
    ["quality", "access", "network"],
  ],
};

/** The settings index: the account card, one row per section with its health line, the version. */
export function Index() {
  const layout = useLayout();
  return (
    <div className="flex flex-col gap-6">
      <AccountCard />
      {GROUPS[layout].map((group) => (
        <div key={group.join()} className={SETTINGS_CARD}>
          {group.map((id) => {
            const Row = ROWS[id];
            return <Row key={id} />;
          })}
        </div>
      ))}
      <VersionLine />
    </div>
  );
}
