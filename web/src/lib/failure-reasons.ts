import { formatCountOf, upperFirst } from "@/lib/format";

interface TriedReason {
  readonly reason: string;
  readonly copies: number;
}

type None = "neither" | "none";

// How a cause ends "2 copies tried, …": for one copy, for several that all failed for it,
// and for the newest of several that failed for different ones.
interface TriedWords {
  readonly one: string;
  readonly every: (none: None) => string;
  readonly last: string;
}

// `$1` and `$2` in a cause's label and in its words for one copy and the last one are what
// `test` captured.
interface Cause {
  readonly test: RegExp;
  readonly label: string;
  // `null` for a cause no download ends with.
  readonly tried: TriedWords | null;
}

function missing(test: RegExp, noun: "song" | "songs"): Cause {
  return {
    test,
    label: `Didn't have the missing ${noun}`,
    tried: {
      one: `it didn't have the missing ${noun}`,
      every: (none) => `${none} had the missing ${noun}`,
      last: `the last one didn't have the missing ${noun}`,
    },
  };
}

// Words that say the same of any number of copies.
function alike(words: string): TriedWords {
  return { one: words, every: () => words, last: words };
}

const MISSING_SONG = missing(/holds no copy of the wanted track/i, "song");
const MISSING_SONGS = missing(/imported no new files/i, "songs");

/** What an import says of a file whose place another file holds. */
export const IMPORT_CONFLICT_LABEL = "Another file has its name";

const REFUSED_TWICE = /^grab refused twice: /i;
const REFUSED_TWICE_LABEL = "Refused twice when grabbed";

// Every reason cider stores, the first that matches: a transfer the peer refused also says
// that no file transferred, and a dead post that the download client reported an error.
const CAUSES: readonly Cause[] = [
  MISSING_SONG,
  MISSING_SONGS,
  {
    test: /matched no track of (its|the) album/i,
    label: "Wasn't the right music",
    tried: {
      one: "it wasn't the right music",
      every: (none) => `${none} was the right music`,
      last: "the last one wasn't the right music",
    },
  },
  {
    test: /holds the wanted track's name/i,
    label: "Another file has the song's name",
    tried: alike("another file has the song's name"),
  },
  {
    test: /^import conflict: /i,
    label: IMPORT_CONFLICT_LABEL,
    tried: null,
  },
  {
    test: /matched no (wanted episode|episode the library wants)/i,
    label: "Had no episode cider wanted",
    tried: {
      one: "it had no episode cider wanted",
      every: (none) => `${none} had an episode cider wanted`,
      last: "the last one had no episode cider wanted",
    },
  },
  {
    test: /holds no audio file/i,
    label: "Had no music files",
    tried: {
      one: "it had no music files",
      every: (none) => `${none} had music files`,
      last: "the last one had no music files",
    },
  },
  {
    test: /holds no video file/i,
    label: "Had no video file",
    tried: {
      one: "it had no video file",
      every: (none) => `${none} had a video file`,
      last: "the last one had no video file",
    },
  },
  {
    test: /movie file is too small/i,
    label: "Too small to be the whole movie",
    tried: {
      one: "it was too small to be the whole movie",
      every: (none) => `${none} was big enough to be the whole movie`,
      last: "the last one was too small to be the whole movie",
    },
  },
  {
    test: /video is only (\d+) of (\d+) minutes long/i,
    label: "Only $1 of $2 minutes long",
    tried: {
      one: "it was only $1 of $2 minutes long",
      every: (none) => `${none} was the whole length`,
      last: "the last one was only $1 of $2 minutes long",
    },
  },
  {
    test: /video states no length/i,
    label: "Its length couldn't be read",
    tried: {
      one: "its length couldn't be read",
      every: () => "their lengths couldn't be read",
      last: "the last one's length couldn't be read",
    },
  },
  {
    test: /^the file in the library states no length/i,
    label: "Your file's length couldn't be read",
    tried: alike("your file's length couldn't be read"),
  },
  {
    test: /rejected by the peer/i,
    label: "The other person refused the files",
    tried: {
      one: "the other person refused the files",
      every: () => "the other people refused the files",
      last: "the other person refused the last one",
    },
  },
  {
    test: /still waiting in the peer's queue/i,
    label: "The other person never sent the files",
    tried: {
      one: "the other person never sent the files",
      every: () => "the other people never sent the files",
      last: "the other person never sent the last one",
    },
  },
  {
    test: /no file transferred|did not transfer|file in the album batch failed to transfer/i,
    label: "The transfer broke off",
    tried: {
      one: "the transfer broke off",
      every: () => "the transfers broke off",
      last: "the last transfer broke off",
    },
  },
  {
    test: /peer folder drifted/i,
    label: "The other person's folder had changed",
    tried: {
      one: "the other person's folder had changed",
      every: () => "the other people's folders had changed",
      last: "the last folder had changed",
    },
  },
  {
    test: /peer did not answer/i,
    label: "The other person didn't answer",
    tried: {
      one: "the other person didn't answer",
      every: () => "the other people didn't answer",
      last: "the last person didn't answer",
    },
  },
  {
    test: /sabnzbd\.org\/|not enough repair blocks|FAILURE\/HEALTH/i,
    label: "Parts were gone from Usenet",
    tried: {
      one: "parts of it were gone from Usenet",
      every: () => "parts of each were gone from Usenet",
      last: "parts of the last one were gone from Usenet",
    },
  },
  {
    test: /^stalled/i,
    label: "Stopped moving",
    tried: {
      one: "it stopped moving",
      every: () => "they stopped moving",
      last: "the last one stopped moving",
    },
  },
  {
    test: /^download vanished/i,
    label: "Disappeared from the download client",
    tried: {
      one: "it disappeared from the download client",
      every: () => "they disappeared from the download client",
      last: "the last one disappeared from the download client",
    },
  },
  {
    test: /source files were deleted outside cider/i,
    label: "Its files were deleted before the import",
    tried: {
      one: "its files were deleted before the import",
      every: () => "their files were deleted before the import",
      last: "the last one's files were deleted before the import",
    },
  },
  {
    test: /^its download was imported for another title/i,
    label: "Went to another title",
    tried: {
      one: "it went to another title",
      every: () => "they went to another title",
      last: "the last one went to another title",
    },
  },
  {
    test: /no library target/i,
    label: "Fitted nothing in the library",
    tried: {
      one: "it fitted nothing in the library",
      every: (none) => `${none} fitted anything in the library`,
      last: "the last one fitted nothing in the library",
    },
  },
  {
    test: /^its library title was deleted$/i,
    label: "Its title was deleted",
    tried: alike("the title was deleted"),
  },
  {
    test: /^the track it was grabbed for was deleted$/i,
    label: "Its song was deleted",
    tried: alike("the song was deleted"),
  },
  {
    test: /^the request it was grabbed for was taken back$/i,
    label: "Its request was cancelled",
    tried: alike("the request was cancelled"),
  },
  {
    test: /without landing this episode$/i,
    label: "Didn't have this episode",
    tried: null,
  },
  {
    test: /^grab failed before it could be recorded$/i,
    label: "cider couldn't record the download",
    tried: null,
  },
  {
    test: /^download client reported an error/i,
    label: "The download client gave an error",
    tried: alike("the download client gave an error"),
  },
  {
    test: /^deleted by operator$/i,
    label: "Deleted by you",
    tried: null,
  },
];

function causeOf(reason: string): Cause | undefined {
  const said = reason.replace(REFUSED_TWICE, "");
  return CAUSES.find(({ test }) => test.test(said));
}

function filled(words: string, { test }: Cause, reason: string): string {
  const captured = test.exec(reason);
  return words.replace(/\$(\d)/g, (place, at: string) => captured?.[Number(at)] ?? place);
}

/** Why one release failed, in plain words; as stored when cider does not know the reason. */
export function failureLabel(reason: string): string {
  const cause = causeOf(reason);
  if (cause !== undefined) {
    return filled(cause.label, cause, reason);
  }
  return REFUSED_TWICE.test(reason) ? REFUSED_TWICE_LABEL : upperFirst(reason);
}

/**
 * How `copies` copies of one title failed: "2 copies tried, neither had the missing song".
 * `reasons` come newest first, at least one; when they differ, the newest speaks, and one
 * stored empty leaves the count alone.
 */
export function triedSentence(copies: number, reasons: readonly TriedReason[]): string {
  const tried = `${formatCountOf(copies, { one: "copy", many: "copies" })} tried`;
  const causes = reasons.map(({ reason }) => causeOf(reason));
  // One copy that lacked the one song asked for makes the day's story about that song.
  const [newest, ...older] = causes.includes(MISSING_SONG)
    ? causes.map((cause) => (cause === MISSING_SONGS ? MISSING_SONG : cause))
    : causes;
  const stored = reasons[0]?.reason ?? "";
  if (!newest?.tried) {
    // A grab retired before reasons were stored has none.
    if (stored === "") {
      return tried;
    }
    return copies === 1 ? `${tried}: ${stored}` : `${tried}, the last one: ${stored}`;
  }
  const words = newest.tried;
  if (older.some((cause) => cause !== newest)) {
    return `${tried}, ${filled(words.last, newest, stored)}`;
  }
  return copies === 1
    ? `${tried}, ${filled(words.one, newest, stored)}`
    : `${tried}, ${words.every(copies === 2 ? "neither" : "none")}`;
}
