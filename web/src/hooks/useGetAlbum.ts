import { useMutation, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { api } from "@/lib/api";
import { albumAddedNotice } from "@/lib/musicMeta";
import { invalidateLibrary } from "@/lib/ws";

/** One album of an artist the library holds, by its MusicBrainz release group. */
interface HeldArtistAlbum {
  readonly artistId: number;
  readonly releaseGroup: string;
}

/**
 * Gets one album of an artist the library holds: the server monitors it, stored first when
 * it is new, and searches that album alone. A success says so in a notice and re-reads the
 * library; a refusal is the mutation's error.
 */
export function useGetAlbum() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ artistId, releaseGroup }: HeldArtistAlbum) =>
      api.addArtistAlbum(artistId, { release_group_mb_id: releaseGroup }),
    onSuccess: (album) => {
      void invalidateLibrary(queryClient, "music");
      toast.success(albumAddedNotice(album));
    },
  });
}
