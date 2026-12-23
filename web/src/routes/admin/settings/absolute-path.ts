import { z } from "zod";

/** A path on the server, trimmed; `says` holds the form's own words for a blank one and one that is not absolute. */
export function absolutePath(says: { blank: string; relative: string }) {
  return z.string().trim().min(1, { error: says.blank }).startsWith("/", { error: says.relative });
}
