import type { ReactNode } from "react";
import type { RouteObject } from "react-router";

/**
 * The single root route. `App` keeps its descendant `<Routes>`; the splat root
 * gives every descendant a data-router context so `useBlocker` works.
 */
export function appRoutes(root: ReactNode): RouteObject[] {
  return [{ path: "*", element: root }];
}
