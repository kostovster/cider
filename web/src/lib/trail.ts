import { NavigationType } from "react-router";

import { unreachable } from "@/lib/utils";

interface Place {
  readonly key: string;
  readonly pathname: string;
  readonly search: string;
  readonly hash: string;
}

/** A page by its path, and by the whole address it was opened by. */
export interface OpenedPage {
  readonly path: string;
  readonly address: string;
}

interface Step {
  readonly key: string;
  readonly page: OpenedPage;
}

/**
 * How the shown page was reached: loaded afresh, opened from another page, or gone back or
 * forward to in this trail. `left` is the page left for it, `null` when none was.
 */
export interface Arrival {
  readonly how: "load" | "forward" | "history";
  readonly left: OpenedPage | null;
}

/** The pages this tab walked, in the browser history's order; `steps[at]` is the shown one. */
export interface Trail {
  readonly steps: readonly Step[];
  readonly at: number;
  readonly arrival: Arrival;
}

/** How a page opened with no trail behind it was reached. */
export const LOADED: Arrival = { how: "load", left: null };

function stepAt({ key, pathname, search, hash }: Place): Step {
  return { key, page: { path: pathname, address: `${pathname}${search}${hash}` } };
}

/** The trail of a tab that opened at `place`. */
export function startTrail(place: Place): Trail {
  return { steps: [stepAt(place)], at: 0, arrival: LOADED };
}

/** The path of the page before the shown one, `null` when this tab walked none. */
export function previousPath({ steps, at }: Trail): string | null {
  return steps[at - 1]?.page.path ?? null;
}

/**
 * The trail after the router went to `place` by `action`; the same trail when it is there
 * already. A history move to an entry the trail does not hold, as after a reload, starts anew.
 */
export function walk(
  trail: Trail,
  { action, place }: { action: NavigationType; place: Place },
): Trail {
  const { steps, at, arrival } = trail;
  const here = steps[at];
  if (here?.key === place.key) {
    return trail;
  }
  const next = stepAt(place);
  const left = here === undefined || here.page.path === next.page.path ? null : here.page;
  switch (action) {
    case NavigationType.Push:
      return {
        steps: [...steps.slice(0, at + 1), next],
        at: at + 1,
        arrival: { how: "forward", left },
      };
    case NavigationType.Replace: {
      const replaced = left === null && here ? { ...next, page: here.page } : next;
      return {
        steps: steps.map((step, i) => (i === at ? replaced : step)),
        at,
        arrival: left === null ? arrival : { how: "forward", left },
      };
    }
    case NavigationType.Pop: {
      const known = steps.findIndex((step) => step.key === place.key);
      return known === -1
        ? { steps: [next], at: 0, arrival: { how: "load", left } }
        : { steps, at: known, arrival: { how: "history", left } };
    }
    default:
      return unreachable(action, `unknown navigation: ${String(action)}`);
  }
}
