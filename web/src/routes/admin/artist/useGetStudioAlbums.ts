import { useRef } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, type ArtistDetailView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { albumCountLabel } from "@/lib/musicMeta";
import { invalidateLibrary } from "@/lib/ws";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";

/**
 * `getAll` asks, then gets the studio albums the artist lacks and says how many it got; a
 * failure stays in the question. `menuRef` is the button that takes the focus back.
 */
export function useGetStudioAlbums({ artist, studio_albums_lacking: lacking }: ArtistDetailView) {
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const menuRef = useRef<HTMLButtonElement>(null);
  const getAll = async () => {
    let got = 0;
    try {
      await confirm({
        drawn: true,
        title: `Get ${formatCountOf(lacking, { one: "studio album", many: "studio albums" })}?`,
        description: `cider downloads every studio album by ${artist.name} that you don't have in full.`,
        confirmLabel: `Get ${albumCountLabel(lacking)}`,
        returnFocus: () => menuRef.current,
        action: async () => {
          got = (await api.getStudioAlbums(artist.id)).albums;
        },
      });
    } catch (error) {
      if (error instanceof ConfirmCancelledError) {
        return;
      }
      throw error;
    }
    void invalidateLibrary(queryClient, "music");
    if (got === 0) {
      toast(`Nothing left to get by ${artist.name}`);
    } else {
      toast.success(`Getting ${albumCountLabel(got)} by ${artist.name}`);
    }
  };
  return { getAll, menuRef, dialog };
}
