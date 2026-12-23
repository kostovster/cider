import type { DeleteFileOutcome, FileDeletePurpose } from "@/lib/api";
import { formatCountOf } from "@/lib/format";

/**
 * The toast a completed file delete shows.
 *
 * The release of a file that records no download is unknown, and an explicit
 * operator choice that did nothing must not read as if it worked.
 */
export function deleteFileMessage(
  outcome: DeleteFileOutcome,
  purpose: FileDeletePurpose["kind"],
): string {
  if (purpose === "get_another") {
    return outcome.blocklist_unresolved
      ? "File deleted, searching for another copy. No download could be tied to it, so the same release may come back"
      : "File deleted, searching for another copy";
  }
  if (outcome.blocklisted) {
    // A season-pack release backs every episode it covered, so blocking it
    // affects more than the one file just deleted — say so rather than imply
    // the blast radius is this file alone.
    return "File deleted; the release it came from won't be downloaded again";
  }
  if (outcome.barred_for_track) {
    return "File deleted; the release it came from won't be downloaded for this song again";
  }
  if (outcome.blocklist_unresolved) {
    return "File deleted, but no completed download could be tied to it, so nothing was blocked";
  }
  return "File deleted";
}

/**
 * What getting another copy of a file searches for, `missingTracks` being the tracks its
 * album already lacks.
 */
export function anotherCopySearch(missingTracks: number): string {
  return missingTracks === 0
    ? "Searches for one now"
    : `Searches for one now, and for the album’s ${formatCountOf(missingTracks, {
        one: "missing track",
        many: "missing tracks",
      })}`;
}

/** The deepest folder holding every one of `paths`, or `null` for none. */
export function commonFolder(paths: readonly string[]): string | null {
  const folders = paths.map((path) => path.split("/").slice(0, -1));
  const first = folders[0];
  if (first === undefined) {
    return null;
  }
  let depth = first.length;
  for (const folder of folders) {
    depth = Math.min(depth, folder.length);
    for (let i = 0; i < depth; i += 1) {
      if (folder[i] !== first[i]) {
        depth = i;
        break;
      }
    }
  }
  const common = first.slice(0, depth).join("/");
  return common === "" ? (depth > 0 ? "/" : null) : common;
}
