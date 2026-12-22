import { createContext, useContext } from "react";

import { LOADED, previousPath, type Arrival, type Trail } from "@/lib/trail";

export const TrailContext = createContext<Trail | null>(null);

/** The path of the page before the shown one, `null` when this tab came from none. */
export function usePreviousPath(): string | null {
  const trail = useContext(TrailContext);
  return trail === null ? null : previousPath(trail);
}

/** How the shown page was reached; a new object for each page reached. */
export function useArrival(): Arrival {
  return useContext(TrailContext)?.arrival ?? LOADED;
}
