import { useMutation, useQueryClient, type QueryKey } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, type SearchMissingView } from "@/lib/api";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import {
  albumSearchMissingMessage,
  searchMissingFailed,
  searchMissingMessage,
} from "@/lib/searchMissing";
import { unreachable } from "@/lib/utils";
import { invalidateLibrary } from "@/lib/ws";

/**
 * What a Search missing runs over: a movie, a series' missing episodes, an artist's
 * monitored albums, or one album.
 */
export type SearchMissingTarget =
  | { readonly kind: "movie"; readonly id: number }
  | { readonly kind: "series"; readonly id: number }
  | { readonly kind: "artist"; readonly id: number }
  | { readonly kind: "album"; readonly id: number; readonly title: string };

/** The words a failed run shows where it was started, when the server sends none. */
export const SEARCH_FAILED = "The search failed.";

async function run(target: SearchMissingTarget): Promise<SearchMissingView> {
  switch (target.kind) {
    case "movie":
      return api.searchMissingMovie(target.id);
    case "series":
      return api.searchMissingSeries(target.id);
    case "artist":
      return api.searchMissingArtist(target.id);
    case "album":
      return api.searchMissingAlbum(target.id);
    default:
      return unreachable(target, `Unhandled search target: ${String(target)}`);
  }
}

function confirmation(target: SearchMissingTarget, result: SearchMissingView): string {
  return target.kind === "album"
    ? albumSearchMissingMessage(target.title, result)
    : searchMissingMessage(target.kind, result);
}

/** What a caller adds to a run: the name its toast leads with, and more queries to refetch. */
export interface SearchMissingOptions {
  readonly subject?: string;
  readonly alsoInvalidates?: readonly QueryKey[];
}

/**
 * Search missing as a mutation: a finished run toasts what it did ("<subject>: …"
 * with a subject) and refetches what a change to its library can move, Home
 * included; a failed one (an HTTP error, or a tally with errors, nothing grabbed
 * and nothing left for the background search) is the mutation's error, for the
 * caller to show where it was started.
 * `alsoInvalidates` is refetched after either.
 */
export function useSearchMissing(
  target: SearchMissingTarget,
  { subject, alsoInvalidates = [] }: SearchMissingOptions = {},
) {
  const queryClient = useQueryClient();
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
      const message = confirmation(target, result);
      toast.success(subject === undefined ? message : `${subject}: ${message}`);
      void invalidateLibrary(queryClient, TITLE_LIBRARY[target.kind]);
    },
    onSettled: () => {
      for (const queryKey of alsoInvalidates) {
        void queryClient.invalidateQueries({ queryKey });
      }
    },
  });
}
