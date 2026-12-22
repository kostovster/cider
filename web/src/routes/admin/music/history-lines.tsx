import { Link } from "react-router";

import { formatDayMonth } from "@/lib/format";
import { titlePath } from "@/lib/titlePath";
import { useLayout } from "@/hooks/useLayout";
import type { HistoryEntry } from "@/routes/admin/music/history";

/**
 * A History card list in the order given, or the `empty` sentence when there is nothing. On
 * the phone a line that names an album is one link to it, without the release's name.
 */
export function HistoryLines({
  entries,
  empty,
}: {
  entries: readonly HistoryEntry[];
  empty: string;
}) {
  const phone = useLayout() === "phone";
  if (entries.length === 0) {
    return (
      <p className="rounded-lg border border-border bg-card px-4 py-3 text-body text-muted-foreground shadow-card">
        {empty}
      </p>
    );
  }
  return (
    <ul className="@container divide-y divide-border rounded-lg border border-border bg-card shadow-card">
      {entries.map((entry) => {
        if (entry.onOpen !== undefined) {
          return <OpeningLine key={entry.key} entry={entry} onOpen={entry.onOpen} />;
        }
        return phone && entry.album !== null ? (
          <PhoneAlbumLine key={entry.key} entry={entry} album={entry.album} />
        ) : (
          <Line key={entry.key} entry={entry} />
        );
      })}
    </ul>
  );
}

function OpeningLine({ entry, onOpen }: { entry: HistoryEntry; onOpen: () => void }) {
  return (
    <li>
      <button
        type="button"
        onClick={onOpen}
        className="group flex min-h-11 w-full items-center gap-3 px-4 py-2 text-left text-body focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
      >
        <span className="min-w-0 flex-1 text-link group-hover:underline">{entry.text}</span>{" "}
        <span className="shrink-0 text-muted-foreground tabular-nums">
          {formatDayMonth(entry.at)}
        </span>
      </button>
    </li>
  );
}

function Line({ entry }: { entry: HistoryEntry }) {
  return (
    <li className="flex min-h-11 items-center gap-3 px-4 py-2 text-body @max-[20rem]:flex-col @max-[20rem]:items-stretch @max-[20rem]:gap-0">
      <span className="min-w-0 flex-1 truncate @max-[20rem]:wrap-break-word @max-[20rem]:whitespace-normal">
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
  );
}

function PhoneAlbumLine({
  entry,
  album,
}: {
  entry: HistoryEntry;
  album: NonNullable<HistoryEntry["album"]>;
}) {
  return (
    <li>
      <Link
        to={titlePath("album", album.id)}
        className="flex min-h-14 flex-col justify-center px-4 py-2 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
      >
        <span className="flex items-baseline gap-3 text-body">
          <span className="min-w-0 flex-1 truncate font-medium text-link">{album.title}</span>{" "}
          <span className="shrink-0 text-muted-foreground tabular-nums">
            {formatDayMonth(entry.at)}
          </span>
        </span>{" "}
        <span className="truncate text-small text-muted-foreground">{entry.text}</span>
      </Link>
    </li>
  );
}
