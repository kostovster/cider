import type { DeleteFileOutcome } from "@/lib/api";

/**
 * The toast a completed file delete shows.
 *
 * The blocklist opt-in can find no originating release — a manually imported
 * file, or a grab predating the typed target link — and an explicit operator
 * choice that did nothing must not read as if it worked.
 */
export function deleteFileMessage(outcome: DeleteFileOutcome): string {
  if (outcome.blocklisted) {
    // A season-pack release backs every episode it covered, so blocking it
    // affects more than the one file just deleted — say so rather than imply
    // the blast radius is this file alone.
    return "File deleted; the release it came from won't be downloaded again";
  }
  if (outcome.blocklist_unresolved) {
    return "File deleted, but no completed download could be tied to it, so nothing was blocked";
  }
  return "File deleted";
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
