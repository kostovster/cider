import type { AlbumDetailView } from "@/lib/api";
import { isMissing } from "@/lib/status/library";

export type AlbumMainAction =
  | { readonly kind: "search" }
  | { readonly kind: "get" | "get_missing"; readonly releaseGroup: string };

/**
 * What the album page's main button does: gets an album not watched, or what one held in part
 * lacks, or searches a watched one that is missing; `null` when cider can fetch nothing for it now.
 */
export function albumMainAction({ album, tracks }: AlbumDetailView): AlbumMainAction | null {
  if (album.state === "available" || album.state === "downloading") {
    return null;
  }
  if (album.monitored) {
    return isMissing(album) ? { kind: "search" } : null;
  }
  const lacks = tracks.length === 0 || tracks.some((track) => track.state === "missing");
  if (!album.mb_id || !lacks) {
    return null;
  }
  return {
    kind: album.have_track_count === 0 ? "get" : "get_missing",
    releaseGroup: album.mb_id,
  };
}
