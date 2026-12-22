import type { LibraryHitView } from "@/lib/api";
import { byMatch, nameQuery } from "@/lib/names";

/** The group that stands first in the palette, its first row the one Enter runs. */
export type LeadingGroup = "library" | "actions" | "settings" | "provider";

interface Leaders {
  readonly library: Pick<LibraryHitView, "match" | "held"> | undefined;
  readonly actions: { readonly label: string } | undefined;
  readonly settings: { readonly label: string } | undefined;
}

/** Which group answers what was typed best, judged by the first row of each; the commands with nothing typed. */
export function leadingGroup(typed: string, { library, actions, settings }: Leaders): LeadingGroup {
  const query = nameQuery(typed);
  if (query === null) {
    return "actions";
  }
  const labelled = [
    ...(actions ? [{ group: "actions" as const, title: actions.label }] : []),
    ...(settings ? [{ group: "settings" as const, title: settings.label }] : []),
  ];
  const [named] = byMatch(labelled, query, (row) => row);
  const match = named ? query.match(named) : null;
  if (named === undefined || match === null || match === "words") {
    return library ? "library" : "provider";
  }
  const heldByThatName = library?.match === "exact" && library.held;
  const libraryIsWeaker =
    !library || library.match === "words" || (match === "exact" && !heldByThatName);
  return libraryIsWeaker ? named.group : "library";
}
