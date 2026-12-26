import type { LeftOutReason, StayReasonView } from "@/lib/api";
import { formatCountOf } from "@/lib/format";
import { unreachable } from "@/lib/utils";

const SONGS = { one: "song", many: "songs" } as const;
const MORE_SONGS = { one: "more song", many: "more songs" } as const;

/** Why the tidy-up of the music folders leaves an album as it is, in one line. */
export function stayWords(reason: StayReasonView): string {
  switch (reason.kind) {
    case "unknown_songs":
      return `cider does not know ${reason.first}${
        reason.more === 0 ? "" : ` and ${formatCountOf(reason.more, MORE_SONGS)}`
      }`;
    case "other_titles":
      return reason.more === 0
        ? `${reason.first} carries the title of another song of this album`
        : `${formatCountOf(reason.more + 1, SONGS)} carry the title of another song of this album`;
    case "unknown_artists":
      return `cider is still looking up the ${
        reason.more === 0 ? "artist" : "artists"
      } of ${formatCountOf(reason.more + 1, SONGS)}`;
    case "name_wanted_twice":
      return `two songs would both be named ${reason.name}`;
    case "name_held":
      return `another file already has the name ${reason.name}`;
    case "name_too_long":
      return `the new name ${reason.name} is too long`;
    case "song_missing":
      return `${reason.name} is not on the disk`;
    case "no_plain_file":
      return `${reason.name} is a link, not a file`;
    case "outside_library":
      return `${reason.path} is in none of your library folders`;
    case "other_library_folder":
      return `${reason.path} is in another library folder than its artist`;
    case "link_refused":
      return `the disk did not let cider rename ${reason.name}`;
    case "unreadable":
      return "cider could not read its files";
    case "changed":
      return "it changed while cider was moving it";
    default:
      return unreachable(reason, `unknown stay reason: ${JSON.stringify(reason)}`);
  }
}

const LEFT_OUT = {
  missing: "cider can't find it",
  no_access: "cider can't open it",
  read_only: "cider can't write to it",
  case_blind: "its disk does not tell upper from lower case",
} as const satisfies Record<LeftOutReason, string>;

/** What follows a library folder's path to say why the tidy-up leaves the folder out. */
export function leftOutWords(reason: LeftOutReason): string {
  return `is left out, ${LEFT_OUT[reason]}`;
}
