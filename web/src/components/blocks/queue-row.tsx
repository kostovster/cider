import { Link } from "react-router";
import { useMutation } from "@tanstack/react-query";
import { Disc3, Download, Film, Pause, Play, Tv, X, type LucideIcon } from "lucide-react";

import { api, type QueueItemView, type StuckGrabView } from "@/lib/api";
import {
  formatByteProgress,
  formatCountOf,
  formatRate,
  formatTimeLeft,
  wholeDaysSince,
  wholePercent,
} from "@/lib/format";
import { MEDIA, TITLE_LIBRARY } from "@/lib/libraryMedia";
import { titlePath } from "@/lib/titlePath";
import { cn, unreachable } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { PHONE_ICON_BUTTON } from "@/components/primitives/phone-search";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";

/** A download to remove: its queue item and the name the confirm shows. */
export interface RemoveTarget {
  readonly queueId: string;
  readonly title: string;
}

const ROW = "grid items-center border-t border-border px-4 py-3 first:border-t-0";

function queueItemTitle(item: QueueItemView): string {
  if (item.title) {
    return item.artist ? `${item.artist} · ${item.title}` : item.title;
  }
  return item.name;
}

function queueItemRoute(item: QueueItemView): string | null {
  if (item.movie_id != null) {
    return titlePath("movie", item.movie_id);
  }
  if (item.series_id != null) {
    return titlePath("series", item.series_id);
  }
  return item.album_id != null ? titlePath("album", item.album_id) : null;
}

function targetRoute(target: StuckGrabView["target"]): string | null {
  return target === null ? null : titlePath(target.kind, target.id);
}

// On the phone the link is a block padded to a 44 px target.
function TitleText({ title, to, layout }: { title: string; to: string | null; layout: Layout }) {
  return to ? (
    <Link
      to={to}
      className={cn(
        "hover:underline focus-visible:underline focus-visible:outline-none",
        layout === "phone" && "-my-2.5 block py-2.5",
      )}
    >
      {title}
    </Link>
  ) : (
    title
  );
}

function queueIcon(item: QueueItemView): LucideIcon {
  if (item.album_id != null) {
    return Disc3;
  }
  if (item.movie_id != null) {
    return Film;
  }
  return item.series_id != null ? Tv : Download;
}

function Cover({ icon: Icon, layout }: { icon: LucideIcon; layout: Layout }) {
  return (
    <span
      aria-hidden
      className={cn(
        "grid shrink-0 place-items-center rounded-[4px] bg-secondary text-muted-foreground",
        layout === "desktop" ? "size-[48px]" : "size-[40px]",
      )}
    >
      <Icon className={layout === "desktop" ? "size-[22px]" : "size-[18px]"} />
    </span>
  );
}

function stateParts(item: QueueItemView): string[] {
  switch (item.state.kind) {
    case "downloading":
      return [
        formatRate(item.speed_bytes_per_sec),
        ...(item.eta_secs != null ? [formatTimeLeft(item.eta_secs)] : []),
      ];
    case "queued":
      return ["Queued"];
    case "paused":
      return ["Paused"];
    case "relocating":
      return ["Finishing"];
    case "completed":
      return ["Done"];
    case "errored":
    case "removed":
      return [];
    default:
      return unreachable(item.state, `Unhandled queue state: ${JSON.stringify(item.state)}`);
  }
}

function PauseButton({ item, onToggle }: { item: QueueItemView; onToggle: () => void }) {
  const paused = item.state.kind === "paused";
  const Icon = paused ? Play : Pause;
  return (
    <Button
      variant="ghost"
      size="icon"
      aria-label={paused ? `Resume ${queueItemTitle(item)}` : `Pause ${queueItemTitle(item)}`}
      onClick={onToggle}
    >
      <Icon className="size-4" aria-hidden />
    </Button>
  );
}

function queueLine(item: QueueItemView): string {
  return [
    item.client,
    formatByteProgress({ done: item.downloaded_bytes, total: item.size_bytes }),
    ...stateParts(item),
  ]
    .filter((part) => part !== "")
    .join(" · ");
}

function QueueLine({ item, layout }: { item: QueueItemView; layout: Layout }) {
  const reason = item.state.kind === "errored" ? item.state.reason : null;
  return (
    <p className={cn("text-small text-muted-foreground", layout === "desktop" && "truncate")}>
      {queueLine(item)}
      {reason ? (
        <>
          {" · "}
          <span className="font-medium text-status-failed">{reason}</span>
        </>
      ) : null}
    </p>
  );
}

function QueueProgress({ item, layout }: { item: QueueItemView; layout: Layout }) {
  const title = queueItemTitle(item);
  const percent = wholePercent(item.progress);
  const desktop = layout === "desktop";
  return (
    <>
      <div className="flex items-baseline gap-2">
        <p
          className={cn(
            "min-w-0 flex-1 font-medium",
            desktop ? "truncate text-body" : "text-body-m break-words",
          )}
          title={desktop ? title : undefined}
        >
          <TitleText title={title} to={queueItemRoute(item)} layout={layout} />
        </p>
        <span className="text-small font-medium text-status-downloading">{percent}%</span>
      </div>
      <div
        role="progressbar"
        aria-label={`${title} progress`}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={percent}
        className="mt-1.5 mb-1 h-1.5 overflow-hidden rounded-[3px] bg-progress-track"
      >
        <div
          className="h-full rounded-[3px] bg-status-downloading-dot"
          style={{ width: `${percent}%` }}
        />
      </div>
    </>
  );
}

function QueueActions({
  item,
  onToggle,
  onRemove,
}: {
  item: QueueItemView;
  onToggle: () => void;
  onRemove: (target: RemoveTarget) => void;
}) {
  const title = queueItemTitle(item);
  const pausable = ["downloading", "queued", "paused"].includes(item.state.kind);
  return (
    <div className="flex gap-1">
      {pausable ? <PauseButton item={item} onToggle={onToggle} /> : null}
      <Button
        variant="ghost"
        size="icon"
        aria-label={`Remove ${title}`}
        onClick={() => onRemove({ queueId: item.id, title })}
      >
        <X className="size-4" aria-hidden />
      </Button>
    </div>
  );
}

/** A download in a client's queue: its progress bar, sizes, speed and time left. */
export function QueueRow({
  item,
  layout,
  onRemove,
}: {
  item: QueueItemView;
  layout: Layout;
  onRemove: (target: RemoveTarget) => void;
}) {
  const toggle = useMutation({
    mutationFn: () =>
      item.state.kind === "paused" ? api.resumeQueueItem(item.id) : api.pauseQueueItem(item.id),
  });
  const desktop = layout === "desktop";
  return (
    <li
      className={cn(
        ROW,
        "min-h-18",
        desktop ? "grid-cols-[48px_1fr_auto] gap-4" : "grid-cols-[40px_1fr] gap-3",
      )}
    >
      <Cover icon={queueIcon(item)} layout={layout} />
      <div className="min-w-0">
        <QueueProgress item={item} layout={layout} />
        <QueueLine item={item} layout={layout} />
        {toggle.isError ? (
          <RowError error={toggle.error} fallback="The download client did not answer." />
        ) : null}
      </div>
      {desktop ? (
        <QueueActions item={item} onToggle={() => toggle.mutate()} onRemove={onRemove} />
      ) : null}
    </li>
  );
}

function stuckIcon(grab: StuckGrabView): LucideIcon {
  return grab.target === null ? Download : MEDIA[TITLE_LIBRARY[grab.target.kind]].icon;
}

function StuckText({
  grab,
  title,
  layout,
}: {
  grab: StuckGrabView;
  title: string;
  layout: Layout;
}) {
  const desktop = layout === "desktop";
  const days = wholeDaysSince(grab.last_progress_at ?? grab.grabbed_at);
  return (
    <div className="min-w-0">
      <p
        className={cn("font-medium", desktop ? "truncate text-body" : "text-body-m break-words")}
        title={desktop ? title : undefined}
      >
        <TitleText title={title} to={targetRoute(grab.target)} layout={layout} />
      </p>
      <p className="text-small text-muted-foreground">
        {grab.client ? `${grab.client} · ` : null}
        <span className="font-medium text-status-missing">
          No progress in {formatCountOf(days, { one: "day", many: "days" })}
        </span>
      </p>
    </div>
  );
}

function StuckRemove({
  title,
  layout,
  onClick,
}: {
  title: string;
  layout: Layout;
  onClick: () => void;
}) {
  return layout === "desktop" ? (
    <Button variant="outline" className={DESKTOP_ROW_ACTION} onClick={onClick}>
      Remove
    </Button>
  ) : (
    <button
      type="button"
      aria-label={`Remove ${title}`}
      onClick={onClick}
      className={cn(PHONE_ICON_BUTTON, "size-[44px]")}
    >
      <X className="size-[22px]" aria-hidden />
    </button>
  );
}

/**
 * An open grab whose bytes have not moved for days. `item` is its queue item,
 * when the client still lists it, whose library name the row shows.
 */
export function StuckGrabRow({
  grab,
  item,
  layout,
  onRemove,
}: {
  grab: StuckGrabView;
  item: QueueItemView | undefined;
  layout: Layout;
  onRemove: (target: RemoveTarget) => void;
}) {
  const title = item ? queueItemTitle(item) : grab.title;
  const queueId = grab.queue_id;
  const desktop = layout === "desktop";
  const handleRemove = queueId === null ? null : () => onRemove({ queueId, title });
  return (
    <li
      className={cn(
        ROW,
        "min-h-18",
        desktop ? "grid-cols-[48px_1fr_auto] gap-4" : "grid-cols-[40px_1fr_44px] gap-3 pr-1",
      )}
    >
      <Cover icon={stuckIcon(grab)} layout={layout} />
      <StuckText grab={grab} title={title} layout={layout} />
      {handleRemove === null ? null : (
        <StuckRemove title={title} layout={layout} onClick={handleRemove} />
      )}
    </li>
  );
}
