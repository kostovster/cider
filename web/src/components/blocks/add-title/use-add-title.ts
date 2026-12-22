import { useEffect, useRef } from "react";
import { useNavigate } from "react-router";
import { useIsMutating, useMutation, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { addQuestions, albumOf, obstacleTo, pickKey, pickKind, pickTitle } from "@/lib/addTitle";
import { ApiError, errorMessage } from "@/lib/api";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { queryKeys } from "@/lib/queryKeys";
import { titlePath } from "@/lib/titlePath";
import { invalidateLibrary } from "@/lib/ws";
import { useGetAlbum } from "@/hooks/useGetAlbum";
import { firstAnswers, type AddAnswers } from "@/components/blocks/add-title/answers";
import {
  inLibraryMeanwhile,
  readLists,
  sendAdd,
  type Added,
} from "@/components/blocks/add-title/send-add";
import type { AddPick } from "@/store/add-title";

const CONFLICT = 409;

type Outcome =
  | { readonly kind: "asks" }
  | ({ readonly kind: "added" } & Added)
  // Its own request has said so in a notice.
  | { readonly kind: "got"; readonly path: string }
  | { readonly kind: "held"; readonly path: string; readonly where: string };

function isConflict(error: unknown): boolean {
  return error instanceof ApiError && error.status === CONFLICT;
}

function refusalMessage(pick: AddPick, error: unknown): string {
  // The server names the album by its MusicBrainz id alone.
  return albumOf(pick) !== null && isConflict(error)
    ? "Another artist in the library has this album, so nothing was added."
    : errorMessage(error, `Couldn't add ${pickTitle(pick)}.`);
}

/**
 * Adds one looked-up title. `choose` adds it at once, or calls `onAsk` when there is
 * something to ask; `add` adds it with the answers given. While an add of the same title
 * runs, wherever it was started, both do nothing and `adding` holds. What the add ends in
 * opens the title's page, after `onAdded`, or stays as `refusal`, while the caller is
 * shown; once it is gone a notice alone says it.
 */
export function useAddTitle(
  pick: AddPick,
  { onAdded, onAsk }: { onAdded: () => void; onAsk?: () => void },
) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const getAlbum = useGetAlbum();
  const shown = useRef(false);
  useEffect(() => {
    shown.current = true;
    return () => {
      shown.current = false;
    };
  }, []);

  const send = async (answers: AddAnswers | null): Promise<Outcome> => {
    const album = albumOf(pick);
    if (album !== null && album.artist_id !== null) {
      const { id } = await getAlbum.mutateAsync({
        artistId: album.artist_id,
        releaseGroup: album.mb_id,
      });
      return { kind: "got", path: titlePath("album", id) };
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
        const held = isConflict(error) ? await inLibraryMeanwhile(pick).catch(() => null) : null;
        if (held === null) {
          throw error;
        }
        return { kind: "held", ...held };
      }
    },
    onSuccess: (outcome) => {
      if (outcome.kind === "asks") {
        if (shown.current) {
          onAsk?.();
        }
        return;
      }
      void invalidateLibrary(queryClient, TITLE_LIBRARY[pick.kind]);
      void queryClient.invalidateQueries({ queryKey: queryKeys.lookups(pickKind(pick)) });
      if (outcome.kind === "added") {
        toast.success(outcome.notice);
      } else if (outcome.kind === "held") {
        const opens = shown.current ? ", so it opens instead" : "";
        toast.info(`“${pickTitle(pick)}” is already ${outcome.where}${opens}.`);
      }
      if (shown.current) {
        onAdded();
        navigate(outcome.path);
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
