import { useQuery } from "@tanstack/react-query";
import { Link } from "react-router";
import { Ban, ChevronRight } from "lucide-react";

import type { BlocklistEntryView } from "@/lib/api";
import { expires, expiryDays } from "@/lib/blocklist";
import { dotJoin, formatCount, formatCountOf } from "@/lib/format";
import { queries } from "@/lib/queries";
import { QueryBand } from "@/components/blocks/query-band";
import { RowTile, SETTINGS_CARD } from "@/components/blocks/settings-row";
import { Skeleton } from "@/components/ui/skeleton";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { BLOCKLIST_PATH } from "@/routes/admin/settings/sections";

function blocked(count: number): string {
  if (count === 0) {
    return "No blocked releases";
  }
  return formatCountOf(count, { one: "blocked release", many: "blocked releases" });
}

function fate(entries: readonly BlocklistEntryView[], layout: Layout): string {
  const expiring = entries.filter(expires).length;
  const staying = entries.length - expiring;
  const days = expiryDays(entries);
  const within = days === null ? "" : ` within ${days} days`;
  const expire = `${formatCount(expiring)} expire${layout === "desktop" ? " on their own" : ""}${within}`;
  const stay = `${formatCount(staying)} stay until you unblock them`;
  if (entries.length === 0) {
    return "Releases cider will not grab again show here";
  }
  if (layout === "phone") {
    return expiring > 0 ? expire : stay;
  }
  return dotJoin([expiring > 0 ? expire : null, staying > 0 ? stay : null]);
}

/** Settings › Downloading › Blocklist: how many releases are blocked, and what happens to them. */
export function BlocklistSummary() {
  const layout = useLayout();
  const blocklist = useQuery(queries.blocklist());
  return (
    <QueryBand
      query={blocklist}
      title="Couldn't load the blocklist"
      loading={<Skeleton aria-hidden className="h-16 w-full rounded-lg" />}
      fallbackMessage="The blocklist could not be read."
    >
      {(entries) => (
        <div className={SETTINGS_CARD}>
          <Link
            to={BLOCKLIST_PATH}
            className="flex min-h-16 items-center gap-3 py-2.5 pr-3 pl-4 outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset lg:py-3 lg:pr-4"
          >
            <RowTile icon={Ban} />
            <span className="block min-w-0 flex-1">
              <span className="block truncate text-body-m font-medium lg:text-body">
                {blocked(entries.length)}
              </span>{" "}
              <span className="block text-small text-muted-foreground lg:truncate">
                {fate(entries, layout)}
              </span>
            </span>
            {layout === "desktop" ? (
              <span className="shrink-0 text-body font-medium text-link">Open</span>
            ) : null}
            <ChevronRight aria-hidden className="size-5 shrink-0 text-muted-foreground lg:size-6" />
          </Link>
        </div>
      )}
    </QueryBand>
  );
}
