import { useMutation, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { api } from "@/lib/api";
import { albumCountLabel } from "@/lib/musicMeta";
import { runBulk } from "@/lib/runBulk";
import { invalidateLibrary } from "@/lib/ws";

/**
 * Stops watching every album of the artist at once. Its notice counts them, and its Undo
 * watches exactly those albums again.
 */
export function useStopWatching(artistId: number) {
  const queryClient = useQueryClient();
  // Never rejects: a failed re-read shows in that query's own error state.
  const reread = () => void invalidateLibrary(queryClient, "music");
  const watchAgain = async (albumIds: number[]) => {
    const { failed } = await runBulk({
      ids: albumIds,
      action: async (albumId) => {
        await api.setAlbumMonitored(artistId, albumId, true);
      },
    });
    if (failed.length > 0) {
      toast.error(`Couldn't watch ${failed.length} of ${albumCountLabel(albumIds.length)} again.`);
    }
    reread();
  };
  return useMutation({
    mutationFn: async () => {
      // Read right before the stop, which reaches an album watched since the page was read too.
      const { albums } = await api.getArtist(artistId);
      const watched = albums.filter((album) => album.monitored).map((album) => album.id);
      await api.updateArtist(artistId, { monitored: false });
      return watched;
    },
    onSuccess: (watched) => {
      reread();
      toast(`Stopped watching ${albumCountLabel(watched.length)}`, {
        // Fire-and-forget is safe: watchAgain reports every failure.
        action: { label: "Undo", onClick: () => void watchAgain(watched) },
      });
    },
  });
}
