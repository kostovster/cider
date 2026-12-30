import {
  Captions,
  CirclePlus,
  CircleX,
  Clock,
  Disc3,
  Film,
  FolderSearch,
  FolderX,
  Link2,
  Rss,
  Unplug,
  type LucideIcon,
} from "lucide-react";
import { Link } from "react-router";

import type { AttentionItem, AttentionKind } from "@/lib/attention";
import { StatusChip } from "@/components/primitives/status-chip";
import { cn } from "@/lib/utils";

const ICONS: Record<AttentionKind, LucideIcon> = {
  clients_not_answering: Unplug,
  root_folders_unusable: FolderX,
  setup_gaps: CirclePlus,
  scan_waiting: FolderSearch,
  source_sitting_out: Rss,
  subtitles_not_answering: Captions,
  review_pending: FolderSearch,
  grabs_stuck: Clock,
  hardlinks_unavailable: Link2,
  movies_missing: Film,
  albums_missing: Disc3,
  titles_got_nothing: CircleX,
};

/** A scan's 4 px progress bar, `progress` from 0 to 1, named by `label`. */
export function ScanBar({
  progress,
  label,
  className,
}: {
  progress: number;
  label: string;
  className?: string;
}) {
  const percent = Math.round(progress * 100);
  return (
    <div
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent}
      className={cn("mt-2 h-1 max-w-90 overflow-hidden rounded-full bg-progress-track", className)}
    >
      <div className="h-full rounded-full bg-muted-foreground" style={{ width: `${percent}%` }} />
    </div>
  );
}

function Row({ item, onOpen }: { item: AttentionItem; onOpen: (() => void) | undefined }) {
  const Icon = ICONS[item.kind];
  return (
    <li className="@container">
      <Link
        to={item.to}
        onClick={onOpen}
        className="grid min-h-15 grid-cols-[32px_minmax(0,1fr)_auto] items-center gap-3 px-4 py-2.5 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
      >
        {/* The neutral tile holds no muted text; the status word carries the tone. */}
        <span
          aria-hidden
          className="grid size-[32px] place-items-center rounded-lg bg-secondary text-foreground"
        >
          <Icon className="size-[16px]" />
        </span>
        <span className="min-w-0">
          <span className="block truncate text-body font-medium max-lg:@max-[20rem]:wrap-break-word max-lg:@max-[20rem]:whitespace-normal">
            {item.title}
          </span>
          <span className="block text-small">
            {item.status ? <StatusChip status={item.status} variant="inline" /> : null}
            {item.detail === "" ? null : (
              <span className="text-muted-foreground">
                {item.status ? ` · ${item.detail}` : item.detail}
              </span>
            )}
          </span>
          {item.progress === undefined ? null : (
            <ScanBar progress={item.progress} label={item.detail} />
          )}
        </span>
        <span className="text-body font-medium text-link">{item.action}</span>
      </Link>
    </li>
  );
}

/** Home's Needs you rows: each one link, ending in its action word; `onOpen` runs as one opens. */
export function AttentionList({
  items,
  onOpen,
}: {
  items: readonly AttentionItem[];
  onOpen?: () => void;
}) {
  return (
    <ul aria-label="Needs you" className="divide-y divide-border">
      {items.map((item) => (
        <Row key={item.key} item={item} onOpen={onOpen} />
      ))}
    </ul>
  );
}
