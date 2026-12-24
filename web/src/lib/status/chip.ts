/**
 * The status vocabulary: every status the UI shows is a `ChipStatus`, a tone and
 * its word, built in this folder from what the server serves and rendered by `StatusChip`.
 */

/** The six status tones. `off` (not monitored, disabled, not checked) draws a hollow dot. */
export type StatusTone = "available" | "missing" | "failed" | "downloading" | "upcoming" | "off";

/** How a settings row's reason line reads: a failure in red, or no failure (`off`) muted. */
export type ReasonTone = Extract<StatusTone, "failed" | "off">;

/** The text colour class of each status tone. */
export const TONE_TEXT: Readonly<Record<StatusTone, string>> = {
  available: "text-status-available",
  missing: "text-status-missing",
  failed: "text-status-failed",
  downloading: "text-status-downloading",
  upcoming: "text-status-upcoming",
  off: "text-muted-foreground",
};

declare const minted: unique symbol;

/** A status as its tone and its word. Only the mappers of `lib/status/` build one. */
export type ChipStatus = {
  readonly tone: StatusTone;
  readonly word: string;
  readonly [minted]: true;
};

export function chip(tone: StatusTone, word: string): ChipStatus {
  // eslint-disable-next-line @typescript-eslint/consistent-type-assertions -- the one place a ChipStatus is made
  return { tone, word } as ChipStatus;
}

export type Entry = { readonly tone: StatusTone; readonly word: string };

/** A settings fact the page computes from its own reads (a count, a configured part). */
export function factChip(tone: "available" | "missing" | "failed", word: string): ChipStatus {
  return chip(tone, word);
}

/** A release on the download blocklist. */
export const BLOCKLISTED: ChipStatus = chip("failed", "Blocklisted");

/** A profile this client cannot edit (a kind or release type it does not know). */
export const CANT_EDIT: ChipStatus = chip("failed", "Can't edit");

/** The session the operator is using now. */
export const THIS_DEVICE: ChipStatus = chip("available", "This device");
