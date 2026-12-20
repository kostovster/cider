import { Link } from "react-router";

import { formatDayMonth } from "@/lib/format";
import { titlePath } from "@/lib/titlePath";
import type { HistoryEntry } from "@/routes/admin/music/history";

/** A History card list in the order given, or the `empty` sentence when there is nothing. */
export function HistoryLines({
  entries,
  empty,
}: {
  entries: readonly HistoryEntry[];
  empty: string;
}) {
  if (entries.length === 0) {
    return (
      <p className="rounded-lg border border-border bg-card px-4 py-3 text-body text-muted-foreground shadow-card">
        {empty}
      </p>
    );
  }
  return (
    <ul className="divide-y divide-border rounded-lg border border-border bg-card shadow-card">
      {entries.map((entry) => (
        <li key={entry.key} className="flex min-h-11 items-center gap-3 px-4 py-2 text-body">
          <span className="min-w-0 flex-1 truncate">
            {entry.album === null ? null : (
              <>
                <Link to={titlePath("album", entry.album.id)} className="font-medium text-link">
                  {entry.album.title}
                </Link>
                {" · "}
              </>
            )}
            {entry.text}
            {entry.release === null ? null : (
              <span className="font-mono text-small text-muted-foreground"> · {entry.release}</span>
            )}
          </span>
          <span className="shrink-0 text-muted-foreground tabular-nums">
            {formatDayMonth(entry.at)}
          </span>
        </li>
      ))}
    </ul>
  );
}
