import { useRef } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, ApiError, type ArtistView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { albumCountLabel } from "@/lib/musicMeta";
import { queryKeys } from "@/lib/queryKeys";
import { invalidateLibrary } from "@/lib/ws";
import {
  ConfirmCancelledError,
  useConfirmDialog,
  type ConfirmOptions,
} from "@/components/primitives/confirm-dialog";

class NothingToGetError extends Error {}

/**
 * `getAll` asks, then gets the studio albums the artist lacks and says how many it got. The
 * question names today's number, read as it opens, and is asked again when that number changed
 * before the answer; a failed get stays in it. `menuRef` is the button that takes the focus back.
 */
export function useGetStudioAlbums({ id, name }: Pick<ArtistView, "id" | "name">) {
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const menuRef = useRef<HTMLButtonElement>(null);
  const shape = { tone: "primary", drawn: true, returnFocus: () => menuRef.current } as const;

  const readLacking = async () => {
    const detail = await api.getArtist(id);
    queryClient.setQueryData(queryKeys.artist(id), detail);
    return detail.studio_albums_lacking;
  };

  // The number got, or `null` when the question was cancelled.
  const askAndGet = async (): Promise<number | null> => {
    let got = 0;
    const question = (lacking: number, before?: number): ConfirmOptions => ({
      ...shape,
      title: `Get ${formatCountOf(lacking, { one: "studio album", many: "studio albums" })}?`,
      description: (
        <>
          {before === undefined ? null : (
            <span role="alert" className="mb-2 block text-foreground">
              This number changed; it was {before} when you were asked. Nothing was downloaded.
            </span>
          )}
          cider downloads every studio album by {name} that you don&apos;t have in full.
        </>
      ),
      confirmLabel: `Get ${albumCountLabel(lacking)}`,
      action: async () => {
        try {
          got = (await api.getStudioAlbums(id, { albums: lacking })).albums;
          return undefined;
        } catch (error) {
          if (!(error instanceof ApiError && error.status === 409)) {
            throw error;
          }
          const now = await readLacking();
          return now === 0 ? undefined : question(now, lacking);
        }
      },
    });
    try {
      await confirm({
        ...shape,
        title: "Get all studio albums?",
        load: async () => {
          const lacking = await readLacking();
          if (lacking === 0) {
            throw new NothingToGetError();
          }
          return question(lacking);
        },
      });
    } catch (error) {
      if (error instanceof ConfirmCancelledError) {
        return null;
      }
      if (!(error instanceof NothingToGetError)) {
        throw error;
      }
    }
    return got;
  };

  const getAll = useMutation({
    mutationFn: askAndGet,
    onSuccess: (got) => {
      if (got === null) {
        return;
      }
      void invalidateLibrary(queryClient, "music");
      if (got === 0) {
        toast(`Nothing left to get by ${name}`);
      } else {
        toast.success(`Getting ${albumCountLabel(got)} by ${name}`);
      }
    },
  });
  return { getAll, menuRef, dialog };
}
