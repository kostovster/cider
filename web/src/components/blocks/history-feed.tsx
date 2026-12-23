import { useState } from "react";
import type { LucideIcon } from "lucide-react";

import { formatCountOf, formatDayMonth } from "@/lib/format";
import { cn } from "@/lib/utils";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { Skeleton } from "@/components/ui/skeleton";

/** One event of a title's history, as its page words it. */
export interface HistoryEntry {
  readonly id: string | number;
  readonly icon: LucideIcon;
  /** The icon's tone, e.g. `text-status-failed`. */
  readonly iconClassName: string;
  readonly title: string;
  /** The release or file it names, set in mono. */
  readonly release?: string | null;
  readonly detail?: string | null;
  /** When it happened (RFC3339). */
  readonly at: string;
}

export const HISTORY_SHOWN = 4;

/**
 * A detail page's History: the newest `shown` events (four unless set), then "N earlier
 * events", which opens the rest in place; `empty` reads when there is none.
 */
export function HistoryFeed({
  rows,
  loading = false,
  empty,
  shown = HISTORY_SHOWN,
}: {
  rows: readonly HistoryEntry[];
  loading?: boolean;
  empty: string;
  shown?: number;
}) {
  const [open, setOpen] = useState(false);
  if (loading && rows.length === 0) {
    return <Skeleton className="h-24 rounded-lg" />;
  }
  if (rows.length === 0) {
    return (
      <p className="rounded-lg border border-border bg-card px-4 py-3 text-body text-muted-foreground shadow-card">
        {empty}
      </p>
    );
  }
  const earlier = rows.length - shown;
  const visible = open || earlier <= 0 ? rows : rows.slice(0, shown);
  return (
    <div className={CARD_SURFACE}>
      <ul className="divide-y divide-border">
        {visible.map((row) => (
          <HistoryRow key={row.id} row={row} />
        ))}
      </ul>
      {earlier > 0 && !open ? (
        <button
          type="button"
          onClick={() => setOpen(true)}
          className="flex min-h-11 w-full items-center border-t border-border px-4 text-left text-body-m font-medium text-link outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset lg:text-body"
        >
          {formatCountOf(earlier, { one: "earlier event", many: "earlier events" })}
        </button>
      ) : null}
    </div>
  );
}

function HistoryRow({ row }: { row: HistoryEntry }) {
  const Icon = row.icon;
  return (
    <li className="flex flex-wrap gap-x-3 px-4 py-3">
      <Icon className={cn("mt-0.5 size-4 shrink-0", row.iconClassName)} aria-hidden />
      {/* Enlarged text leaves the words no room beside the day, which then takes a line. */}
      <div className="min-w-0 flex-1 basis-[min(6rem,60%)]">
        <p className="text-body-m lg:text-body lg:font-medium">{row.title}</p>
        {row.release ? (
          <p className="truncate font-mono text-small text-muted-foreground" title={row.release}>
            {row.release}
          </p>
        ) : null}
        {row.detail ? <p className="text-small text-muted-foreground">{row.detail}</p> : null}
      </div>
      <time
        dateTime={row.at}
        className="ml-auto shrink-0 text-small text-muted-foreground tabular-nums"
      >
        {formatDayMonth(row.at)}
      </time>
    </li>
  );
}
