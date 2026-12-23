import { Link } from "react-router";

import type { ReviewItemView } from "@/lib/api";
import { formatCount, formatCountOf } from "@/lib/format";
import {
  folderArtist,
  folderName,
  itemSearch,
  matchPercent,
  mediaIcon,
  refusedCandidateId,
} from "@/lib/scanReview";
import { REFUSED } from "@/lib/status/scan";
import { cn } from "@/lib/utils";
import { StatusChip } from "@/components/primitives/status-chip";

function rowDetail(item: ReviewItemView): string {
  return [folderArtist(item), formatCountOf(item.folder.file_count, { one: "file", many: "files" })]
    .filter((part) => part !== null && part !== "")
    .join(" · ");
}

function RowEnd({ item, selected }: { item: ReviewItemView; selected: boolean }) {
  if (refusedCandidateId(item) !== null) return <StatusChip status={REFUSED} />;
  const top = item.candidates[0];
  const muted = selected ? "text-muted-on-fill" : "text-muted-foreground";
  if (!top) return <span className={cn("text-small", muted)}>No match</span>;
  return (
    <span className={cn("font-mono text-small tabular-nums", muted)}>
      {matchPercent(top.score)}
    </span>
  );
}

/**
 * The desktop review queue, oldest first: each row's folder, artist, file count
 * and top score, or a Refused chip while a refusal keeps Adopt off.
 */
export function ReviewQueue({
  items,
  total,
  selectedId,
}: {
  items: readonly ReviewItemView[];
  total: number;
  selectedId: number | null;
}) {
  return (
    <nav aria-label="Review queue" className="border-r border-border text-body">
      <div className="flex h-12 items-center justify-between border-b border-border px-4">
        <span className="font-semibold">{`${formatCount(total)} to review`}</span>
        <span className="text-small text-muted-foreground">Oldest first</span>
      </div>
      <ul>
        {items.map((item) => {
          const selected = item.id === selectedId;
          const Icon = mediaIcon(item);
          return (
            <li key={item.id}>
              <Link
                to={{ search: itemSearch(item.id) }}
                replace
                aria-current={selected ? "true" : undefined}
                className={cn(
                  "grid h-16 grid-cols-[32px_1fr_auto] items-center gap-3 border-b border-border px-4 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset",
                  selected && "bg-secondary",
                )}
              >
                <span
                  className={cn(
                    "grid size-8 place-items-center rounded-md text-muted-foreground",
                    selected ? "bg-card" : "bg-secondary",
                  )}
                >
                  <Icon className="size-4" aria-hidden />
                </span>
                <span className="min-w-0">
                  <span className="block truncate font-medium">{folderName(item)}</span>
                  <span
                    className={cn(
                      "block truncate text-small",
                      selected ? "text-muted-on-fill" : "text-muted-foreground",
                    )}
                  >
                    {rowDetail(item)}
                  </span>
                </span>
                <RowEnd item={item} selected={selected} />
              </Link>
            </li>
          );
        })}
      </ul>
      {total > items.length ? (
        <p className="px-4 py-3 text-small text-muted-foreground">
          {`The oldest ${formatCount(items.length)} are listed; the rest join as these are resolved.`}
        </p>
      ) : null}
    </nav>
  );
}
