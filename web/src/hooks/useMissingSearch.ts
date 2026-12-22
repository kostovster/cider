import { useEffect, useRef } from "react";
import { skipToken, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, type MissingSearchProgress } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";

type MissingSearchState =
  | { readonly phase: "idle" }
  | { readonly phase: "starting" }
  | { readonly phase: "start-failed"; readonly error: unknown }
  | { readonly phase: "running"; readonly progress: MissingSearchProgress }
  | { readonly phase: "finished"; readonly progress: MissingSearchProgress };

/** Where the search of every missing album stands, as this tab has seen it, and its start. */
export type MissingSearch = MissingSearchState & { readonly start: () => void };

function isRunning(progress: MissingSearchProgress | undefined): boolean {
  return progress !== undefined && progress.artists_done < progress.artists_total;
}

function finishedText({ artists_total: total, tally }: MissingSearchProgress): string {
  const artists = formatCountOf(total, { one: "artist", many: "artists" });
  const grabbed = formatCountOf(tally.grabbed, { one: "album", many: "albums" });
  const left =
    tally.unreached > 0
      ? `, ${formatCountOf(tally.unreached, { one: "album", many: "albums" })} left for the background search`
      : "";
  return `Searched ${artists}: grabbed ${grabbed}${left}`;
}

function stateOf(
  progress: MissingSearchProgress | undefined,
  start: { isPending: boolean; isError: boolean; error: unknown },
): MissingSearchState {
  if (progress !== undefined && isRunning(progress)) {
    return { phase: "running", progress };
  }
  if (start.isPending) {
    return { phase: "starting" };
  }
  if (start.isError) {
    return { phase: "start-failed", error: start.error };
  }
  return progress === undefined ? { phase: "idle" } : { phase: "finished", progress };
}

/**
 * The server's search of every missing album: starts it, follows its `/ws` progress
 * and says how a run this tab watched ended in a notice, green when it grabbed something.
 */
export function useMissingSearch(): MissingSearch {
  const queryClient = useQueryClient();
  const { data: progress } = useQuery<MissingSearchProgress>({
    queryKey: queryKeys.missingSearch(),
    queryFn: skipToken,
  });
  const start = useMutation({
    mutationFn: () => api.searchAllMissingAlbums(),
    onMutate: () => ({ before: queryClient.getQueryData(queryKeys.missingSearch()) }),
    onSuccess: (started, _variables, context) => {
      // The run starts before the 202 answers: a frame already written is newer than its body.
      if (queryClient.getQueryData(queryKeys.missingSearch()) === context.before) {
        queryClient.setQueryData(queryKeys.missingSearch(), started);
      }
      if (started.artists_total === 0) {
        toast("Nothing missing to search");
      }
    },
  });

  const seen = useRef(progress);
  useEffect(() => {
    const before = seen.current;
    seen.current = progress;
    if (isRunning(before) && progress !== undefined && !isRunning(progress)) {
      const say = progress.tally.grabbed > 0 ? toast.success : toast;
      say(finishedText(progress));
    }
  }, [progress]);

  return { ...stateOf(progress, start), start: () => start.mutate() };
}
