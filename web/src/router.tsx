import type { ReactNode } from "react";
import type { RouteObject } from "react-router";

import { TrailProvider } from "@/components/primitives/trail-provider";

/**
 * The single root route. `App` keeps its descendant `<Routes>`; the splat root
 * gives every descendant a data-router context so `useBlocker` works, and the
 * trail of the pages this tab walked.
 */
export function appRoutes(root: ReactNode): RouteObject[] {
  return [{ path: "*", element: <TrailProvider>{root}</TrailProvider> }];
}
