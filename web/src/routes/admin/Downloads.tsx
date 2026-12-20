import type { ReactNode } from "react";
import { useSearchParams } from "react-router";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, errorMessage, type DownloadsView, type QueueItemView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { cn } from "@/lib/utils";
import { useAnchorHighlight } from "@/hooks/useAnchorHighlight";
import { useLayout, type Layout } from "@/hooks/useLayout";
import {
  ActivityHistory,
  HistorySegment,
  type HistoryFilter,
} from "@/components/blocks/activity-feed";
import { QueueRow, StuckGrabRow, type RemoveTarget } from "@/components/blocks/queue-row";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { useConfirmDialog, ConfirmCancelledError } from "@/components/primitives/confirm-dialog";
import { ContentContainer } from "@/components/primitives/content-container";
import { ErrorState } from "@/components/primitives/error-state";
import { PageHeader } from "@/components/primitives/page-header";
import { Skeleton } from "@/components/ui/skeleton";
import { useQueueContext } from "@/routes/admin/queueSocket";

const HISTORY_PARAM = "history";
const SKELETON_ROWS = 3;

const LISTED: ReadonlySet<QueueItemView["state"]["kind"]> = new Set([
  "downloading",
  "queued",
  "paused",
  "relocating",
  "errored",
]);
const IN_FLIGHT: ReadonlySet<QueueItemView["state"]["kind"]> = new Set([
  "downloading",
  "queued",
  "paused",
]);

function historyFilter(raw: string | null): HistoryFilter {
  return raw === "imported" || raw === "failed" ? raw : "all";
}

function summary({ inFlight, stuck }: { inFlight: number; stuck: number }): string {
  const parts = [
    inFlight > 0 ? `${formatCount(inFlight)} downloading` : "",
    stuck > 0 ? `${formatCount(stuck)} stuck` : "",
  ].filter((part) => part !== "");
  return parts.length > 0 ? parts.join(" · ") : "Nothing is downloading";
}

function Section({
  id,
  title,
  count,
  end,
  layout,
  children,
}: {
  id: string;
  title: string;
  count?: number | undefined;
  end?: ReactNode;
  layout: Layout;
  children: ReactNode;
}) {
  const headingId = `${id}-heading`;
  return (
    <section id={id} tabIndex={-1} aria-labelledby={headingId} className="scroll-mt-4 outline-none">
      <div
        className={cn(
          "flex items-baseline gap-2",
          layout === "desktop" ? "mt-8 mb-3" : "mt-6 mb-2",
        )}
      >
        <h2 id={headingId} className="text-subsection font-semibold">
          {title}
        </h2>
        {count === undefined ? null : (
          <span className="text-body text-muted-foreground">{formatCount(count)}</span>
        )}
        {end ? <span className="ml-auto text-small text-muted-foreground">{end}</span> : null}
      </div>
      {children}
    </section>
  );
}

function SkeletonCard() {
  return (
    <div className={cn(CARD_SURFACE, "flex flex-col gap-4 p-4")}>
      {Array.from({ length: SKELETON_ROWS }, (_, i) => (
        <Skeleton key={i} className="h-10 w-full" />
      ))}
    </div>
  );
}

function EmptyLine({ layout, children }: { layout: Layout; children: ReactNode }) {
  return (
    <p
      className={cn(
        CARD_SURFACE,
        "px-4 py-3 text-muted-foreground",
        layout === "desktop" ? "text-body" : "text-body-m",
      )}
    >
      {children}
    </p>
  );
}

function DownloadList({
  active,
  stuck,
  queue,
  layout,
  onRemove,
}: {
  active: readonly QueueItemView[];
  stuck: DownloadsView["stuck"];
  queue: readonly QueueItemView[] | null;
  layout: Layout;
  onRemove: (target: RemoveTarget) => void;
}) {
  return (
    <ul aria-label="Downloads" className={CARD_SURFACE}>
      {active.map((item) => (
        <QueueRow key={item.id} item={item} layout={layout} onRemove={onRemove} />
      ))}
      {stuck.map((grab) => (
        <StuckGrabRow
          key={grab.grab_id}
          grab={grab}
          item={queue?.find((item) => item.id === grab.queue_id)}
          layout={layout}
          onRemove={onRemove}
        />
      ))}
    </ul>
  );
}

function DownloadingBody({
  active,
  downloads,
  queue,
  layout,
  onRemove,
}: {
  active: readonly QueueItemView[] | null;
  downloads: ReturnType<typeof useDownloads>;
  queue: readonly QueueItemView[] | null;
  layout: Layout;
  onRemove: (target: RemoveTarget) => void;
}) {
  const stuck = downloads.data?.stuck ?? [];
  if (active === null || downloads.isPending) {
    return <SkeletonCard />;
  }
  if (active.length + stuck.length === 0) {
    return downloads.isError ? null : <EmptyLine layout={layout}>Nothing downloading</EmptyLine>;
  }
  return (
    <DownloadList active={active} stuck={stuck} queue={queue} layout={layout} onRemove={onRemove} />
  );
}

function Downloading({
  active,
  downloads,
  queue,
  layout,
  onRemove,
}: {
  active: readonly QueueItemView[] | null;
  downloads: ReturnType<typeof useDownloads>;
  queue: readonly QueueItemView[] | null;
  layout: Layout;
  onRemove: (target: RemoveTarget) => void;
}) {
  const stuck = downloads.data?.stuck ?? [];
  const count = active !== null && downloads.isSuccess ? active.length + stuck.length : undefined;
  return (
    <Section id="downloading" title="Downloading" count={count} layout={layout}>
      <div className="flex flex-col gap-4">
        <DownloadingBody
          active={active}
          downloads={downloads}
          queue={queue}
          layout={layout}
          onRemove={onRemove}
        />
        {downloads.isError ? (
          <ErrorState
            title="Couldn't load the stuck downloads"
            message={errorMessage(downloads.error, "Failed to load the stuck downloads.")}
            // refetch never rejects; a failure renders this error state again.
            onRetry={() => void downloads.refetch()}
          />
        ) : null}
      </div>
    </Section>
  );
}

function History({
  totals,
  layout,
}: {
  totals: DownloadsView["last_30_days"] | undefined;
  layout: Layout;
}) {
  const [params, setParams] = useSearchParams();
  const filter = historyFilter(params.get(HISTORY_PARAM));
  const handleFilterChange = (next: HistoryFilter) => {
    const merged = new URLSearchParams(params);
    if (next === "all") {
      merged.delete(HISTORY_PARAM);
    } else {
      merged.set(HISTORY_PARAM, next);
    }
    setParams(merged, { replace: true, preventScrollReset: true });
  };
  const end = totals
    ? `Last 30 days: ${formatCount(totals.imported)} imported · ${formatCount(totals.failed)} failed`
    : undefined;
  return (
    <Section id="history" title="History" end={end} layout={layout}>
      <div className={layout === "desktop" ? "mb-3" : "mb-2"}>
        <HistorySegment value={filter} onChange={handleFilterChange} />
      </div>
      <ActivityHistory filter={filter} layout={layout} />
    </Section>
  );
}

function useDownloads() {
  return useQuery({
    queryKey: queryKeys.downloads(),
    queryFn: ({ signal }) => api.getDownloads(signal),
  });
}

function useRemoveDownload() {
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const remove = async ({ queueId, title }: RemoveTarget) => {
    try {
      await confirm({
        title: `Remove ${title}?`,
        description:
          "The download client stops it and deletes what it downloaded. cider may grab another release later.",
        confirmLabel: "Remove",
        action: () => api.removeQueueItem(queueId, true),
      });
    } catch (error) {
      if (error instanceof ConfirmCancelledError) {
        return;
      }
      throw error;
    }
    toast.success(`Removed ${title}`);
    // invalidateQueries never rejects; a failed refetch shows in its section.
    void queryClient.invalidateQueries({ queryKey: queryKeys.downloads() });
    void queryClient.invalidateQueries({ queryKey: queryKeys.home() });
  };
  return { remove, dialog };
}

/** What cider is downloading and what imported or failed. */
export function Downloads() {
  useAnchorHighlight();
  const layout = useLayout();
  const downloads = useDownloads();
  const { items } = useQueueContext();
  const { remove, dialog } = useRemoveDownload();

  const stuckIds = new Set(downloads.data?.stuck.map((grab) => grab.queue_id) ?? []);
  const active =
    items?.filter((item) => LISTED.has(item.state.kind) && !stuckIds.has(item.id)) ?? null;
  const description =
    active !== null && downloads.isSuccess
      ? summary({
          inFlight: active.filter((item) => IN_FLIGHT.has(item.state.kind)).length,
          stuck: downloads.data.stuck.length,
        })
      : undefined;

  return (
    <ContentContainer>
      <PageHeader
        title="Downloads"
        back={{ label: "Home", to: "/admin" }}
        description={description}
      />
      <Downloading
        active={active}
        downloads={downloads}
        queue={items}
        layout={layout}
        onRemove={(target) => void remove(target)}
      />
      <History totals={downloads.data?.last_30_days} layout={layout} />
      {dialog}
    </ContentContainer>
  );
}
