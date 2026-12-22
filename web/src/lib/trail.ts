import { NavigationType } from "react-router";

import { unreachable } from "@/lib/utils";

interface Place {
  readonly key: string;
  readonly pathname: string;
}

/**
 * How the shown page was reached: loaded afresh, opened from another page, or gone back or
 * forward to in this trail. `left` is the path of the page left for it, `null` when none was.
 */
export interface Arrival {
  readonly how: "load" | "forward" | "history";
  readonly left: string | null;
}

/** The pages this tab walked, in the browser history's order; `steps[at]` is the shown one. */
export interface Trail {
  readonly steps: readonly Place[];
  readonly at: number;
  readonly arrival: Arrival;
}

/** How a page opened with no trail behind it was reached. */
export const LOADED: Arrival = { how: "load", left: null };

/** The trail of a tab that opened at `place`. */
export function startTrail({ key, pathname }: Place): Trail {
  return { steps: [{ key, pathname }], at: 0, arrival: LOADED };
}

/** The path of the page before the shown one, `null` when this tab walked none. */
export function previousPath({ steps, at }: Trail): string | null {
  return steps[at - 1]?.pathname ?? null;
}

/**
 * The trail after the router went to `place` by `action`; the same trail when it is there
 * already. A history move to an entry the trail does not hold, as after a reload, starts anew.
 */
export function walk(
  trail: Trail,
  { action, place: { key, pathname } }: { action: NavigationType; place: Place },
): Trail {
  const { steps, at, arrival } = trail;
  const here = steps[at];
  if (here?.key === key) {
    return trail;
  }
  const place = { key, pathname };
  const left = here === undefined || here.pathname === pathname ? null : here.pathname;
  switch (action) {
    case NavigationType.Push:
      return {
        steps: [...steps.slice(0, at + 1), place],
        at: at + 1,
        arrival: { how: "forward", left },
      };
    case NavigationType.Replace:
      return {
        steps: steps.map((step, i) => (i === at ? place : step)),
        at,
        arrival: left === null ? arrival : { how: "forward", left },
      };
    case NavigationType.Pop: {
      const known = steps.findIndex((step) => step.key === key);
      return known === -1
        ? { steps: [place], at: 0, arrival: { how: "load", left } }
        : { steps, at: known, arrival: { how: "history", left } };
    }
    default:
      return unreachable(action, `unknown navigation: ${String(action)}`);
  }
}
