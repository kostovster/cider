import { useEffect, useRef } from "react";
import { useNavigate } from "react-router";
import { useIsMutating, useMutation, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { addQuestions, albumOf, obstacleTo, pickKey, pickTitle } from "@/lib/addTitle";
import { errorMessage, isConflict } from "@/lib/api";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { titlePath } from "@/lib/titlePath";
import { invalidateLibrary } from "@/lib/ws";
import { useGetAlbum } from "@/hooks/useGetAlbum";
import { firstAnswers, type AddAnswers } from "@/components/blocks/add-title/answers";
import { markInLibrary, type LibraryPlace } from "@/components/blocks/add-title/mark-in-library";
import {
  inLibraryMeanwhile,
  readLists,
  sendAdd,
  type Added,
  type Held,
} from "@/components/blocks/add-title/send-add";
import type { AddPick } from "@/store/add-title";

type Outcome =
  | { readonly kind: "asks" }
  | ({ readonly kind: "added" } & Added)
  // Its own request has said so in a notice.
  | { readonly kind: "got"; readonly place: LibraryPlace }
  | Held;

function refusalMessage(pick: AddPick, error: unknown): string {
  // The server names the album by its MusicBrainz id alone.
  return albumOf(pick) !== null && isConflict(error)
    ? "The library already has this album or its artist, so nothing was added."
    : errorMessage(error, `Couldn't add ${pickTitle(pick)}.`);
}

/**
 * Adds one looked-up title. `choose` adds it at once, or calls `onAsk` when there is
 * something to ask; `add` adds it with the answers given. While an add of the same title
 * runs, wherever it was started, both do nothing and `adding` holds. What the add ends in
 * opens the title's page, after `onAdded`, or stays as `refusal`, while the caller is
 * `open`. Once it closes or is gone nothing opens and nothing is asked: a notice says what
 * was added or refused.
 */
export function useAddTitle(
  pick: AddPick,
  { open = true, onAdded, onAsk }: { open?: boolean; onAdded: () => void; onAsk?: () => void },
) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const getAlbum = useGetAlbum();
  const shown = useRef(false);
  useEffect(() => {
    shown.current = open;
    return () => {
      shown.current = false;
    };
  }, [open]);

  const getFrom = async (artistId: number, releaseGroup: string): Promise<Outcome> => {
    const { id } = await getAlbum.mutateAsync({ artistId, releaseGroup });
    return { kind: "got", place: { kind: "album", id, artistId } };
  };

  const send = async (answers: AddAnswers | null): Promise<Outcome> => {
    const album = albumOf(pick);
    if (album !== null && album.artist_id !== null) {
      return getFrom(album.artist_id, album.mb_id);
    }
    if (answers !== null) {
      return { kind: "added", ...(await sendAdd(queryClient, { pick, answers })) };
    }
    const lists = await readLists(queryClient, pick);
    if (obstacleTo(pick) !== null || addQuestions(pick, lists).length > 0) {
      return { kind: "asks" };
    }
    const added = await sendAdd(queryClient, { pick, answers: firstAnswers(lists) });
    return { kind: "added", ...added };
  };

  const mutationKey = ["add-title", pickKey(pick)];
  const run = useMutation({
    mutationKey,
    mutationFn: async (answers: AddAnswers | null): Promise<Outcome> => {
      try {
        return await send(answers);
      } catch (error) {
        const found = isConflict(error) ? await inLibraryMeanwhile(pick).catch(() => null) : null;
        if (found === null) {
          throw error;
        }
        return found.kind === "held" ? found : getFrom(found.artistId, found.releaseGroup);
      }
    },
    onSuccess: (outcome) => {
      if (outcome.kind === "asks") {
        if (shown.current) {
          onAsk?.();
        }
        return;
      }
      // Never rejects: a failed re-read shows in that query's own error state.
      void invalidateLibrary(queryClient, TITLE_LIBRARY[pick.kind]);
      markInLibrary(queryClient, pick, outcome.place);
      if (outcome.kind === "added") {
        toast.success(outcome.notice);
      } else if (outcome.kind === "held") {
        const opens = shown.current ? ", so it opens instead" : "";
        toast.info(`“${pickTitle(pick)}” is already ${outcome.where}${opens}.`);
      }
      if (shown.current) {
        onAdded();
        void navigate(titlePath(outcome.place.kind, outcome.place.id));
      }
    },
    onError: (error) => {
      if (!shown.current) {
        toast.error(refusalMessage(pick, error));
      }
    },
  });

  // The one guard against a second add: every row and dialog of a title shares its key.
  const start = (answers: AddAnswers | null) => {
    if (queryClient.isMutating({ mutationKey }) === 0) {
      run.mutate(answers);
    }
  };
  return {
    choose: () => start(null),
    add: (answers: AddAnswers) => start(answers),
    adding: useIsMutating({ mutationKey }) > 0,
    refusal: run.error === null ? null : refusalMessage(pick, run.error),
  };
}
