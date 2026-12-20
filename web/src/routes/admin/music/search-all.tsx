import { Search } from "lucide-react";

import { errorMessage } from "@/lib/api";
import { formatCount, formatCountOf } from "@/lib/format";
import { unreachable } from "@/lib/utils";
import type { MissingSearch } from "@/hooks/useMissingSearch";
import { Button } from "@/components/ui/button";

/** The Missing lens's primary action: "Search all N", then the run's artists done of its total. */
export function SearchAllButton({ search, missing }: { search: MissingSearch; missing: number }) {
  return (
    <Button
      className="h-9 px-3.5 text-body has-[>svg]:px-3.5"
      disabled={search.phase === "running" || search.phase === "starting"}
      onClick={search.start}
    >
      <Search className="size-4" aria-hidden />
      {search.phase === "running"
        ? `Searching ${formatCount(search.progress.artists_done)} of ${formatCount(search.progress.artists_total)} artists`
        : `Search all ${formatCount(missing)}`}
    </Button>
  );
}

/** The run's line under the page title: its tally so far, what failed, or why it did not start. */
export function SearchAllStatus({ search }: { search: MissingSearch }) {
  switch (search.phase) {
    case "start-failed":
      return (
        <span role="alert" className="block text-status-failed">
          {errorMessage(search.error, "Search all could not start.")}
        </span>
      );
    case "running":
      return (
        <span role="status" className="block">
          Searching every missing album:{" "}
          {formatCountOf(search.progress.tally.grabbed, { one: "album", many: "albums" })} grabbed
          so far
        </span>
      );
    case "finished":
      return search.progress.tally.errored > 0 ? (
        <span role="alert" className="block text-status-failed">
          Search all:{" "}
          {formatCountOf(search.progress.tally.errored, { one: "search", many: "searches" })} failed
        </span>
      ) : null;
    case "idle":
    case "starting":
      return null;
    default:
      return unreachable(search, `Unhandled Search all state: ${JSON.stringify(search)}`);
  }
}
