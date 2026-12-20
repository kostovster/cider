import type { AlbumView } from "@/lib/api";
import { libraryChip, type ChipStatus } from "@/lib/status";

/**
 * The album's served state as its one word, Complete for available; `progress` (0–1)
 * adds a running download's percent.
 */
export function albumStateChip(
  album: Pick<AlbumView, "state">,
  progress: number | undefined,
): ChipStatus {
  return album.state === "available"
    ? libraryChip("available", { word: "Complete" })
    : libraryChip(album.state, { progress: progress ?? null });
}
