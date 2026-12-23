import { useMutation, useQueryClient, type QueryKey } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, type SearchMissingView } from "@/lib/api";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { searchMissingFailed, searchNotice, type SearchMissingTarget } from "@/lib/searchMissing";
import { unreachable } from "@/lib/utils";
import { invalidateLibrary } from "@/lib/ws";
import { useDownloadsNotice } from "@/hooks/useDownloadsNotice";

/** The words a failed run shows where it was started, when the server sends none. */
export const SEARCH_FAILED = "The search failed.";

async function run({ kind, id }: SearchMissingTarget): Promise<SearchMissingView> {
  switch (kind) {
    case "movie":
      return api.searchMissingMovie(id);
    case "series":
      return api.searchMissingSeries(id);
    case "artist":
      return api.searchMissingArtist(id);
    case "album":
      return api.searchMissingAlbum(id);
    default:
      return unreachable(kind, `Unhandled search target: ${String(kind)}`);
  }
}

/** What a caller adds to a run: more queries to refetch after it. */
export interface SearchMissingOptions {
  readonly alsoInvalidates?: readonly QueryKey[];
}

/**
 * Search missing as a mutation: a finished run says what it did in a notice naming the
 * title, green with Show when it found something, and refetches what a change to its
 * library can move, Home included; a failed one (an HTTP error, or a tally with errors,
 * nothing grabbed and nothing left for the background search) is the mutation's error,
 * for the caller to show where it was started. `alsoInvalidates` is refetched after either.
 */
export function useSearchMissing(
  target: SearchMissingTarget,
  { alsoInvalidates = [] }: SearchMissingOptions = {},
) {
  const queryClient = useQueryClient();
  const notifyDownload = useDownloadsNotice();
  return useMutation({
    mutationFn: async () => {
      const result = await run(target);
      // A failed search or grab answers 200 with an `errored` tally, not an HTTP error.
      if (searchMissingFailed(target.kind, result)) {
        throw new Error(SEARCH_FAILED);
      }
      return result;
    },
    onSuccess: (result) => {
      const { found, text } = searchNotice(target, result);
      if (found) {
        notifyDownload(text);
      } else {
        toast(text);
      }
      void invalidateLibrary(queryClient, TITLE_LIBRARY[target.kind]);
    },
    onSettled: () => {
      for (const queryKey of alsoInvalidates) {
        void queryClient.invalidateQueries({ queryKey });
      }
    },
  });
}
