import { useRef, useState } from "react";
import { skipToken, useQuery } from "@tanstack/react-query";

import type { ProbeResult } from "@/lib/normalizeProbe";
import { queryKeys, type ConnectionTarget } from "@/lib/queryKeys";
import type { ConnectionCheck } from "@/lib/status";

/** The reason a failed check gives, for a row's reason line; none for any other check. */
export function checkReason(check: ConnectionCheck): string | undefined {
  return check.state === "probed" && !check.result.ok
    ? (check.result.detail ?? check.result.message)
    : undefined;
}

/** A connection's host as its row names it: `192.0.2.10:32400`, and `192.0.2.10` on the phone. */
export function serverHost(url: string): { withPort: string; name: string } {
  try {
    const parsed = new URL(url);
    return { withPort: parsed.host, name: parsed.hostname };
  } catch {
    return { withPort: url, name: url };
  }
}

/** What a connection check found: its probe's verdict, plus anything read beside it. */
export interface Probed {
  readonly result: ProbeResult;
}

type Tested<V> =
  | { readonly kind: "none" }
  | { readonly kind: "testing" }
  | { readonly kind: "tested"; readonly verdict: V | null };

/**
 * A connection's state on Settings › Media servers: what is saved is probed
 * when the page opens and again whenever the saved row changes. `test`'s
 * verdict for the form as typed (`null`, for a form with nothing to probe,
 * reads as unset) stands until the next Test or `reset`; a Test still running
 * when `reset` is called is dropped.
 */
export function useConnectionCheck<S extends object, V extends Probed>({
  target,
  saved,
  probe,
}: {
  target: ConnectionTarget;
  /** The saved connection's probe body, or `null` when nothing is saved to probe. */
  saved: S | null;
  probe: (saved: S) => Promise<V>;
}) {
  const query = useQuery({
    queryKey: queryKeys.connectionCheck(target, saved ?? {}),
    queryFn: saved === null ? skipToken : () => probe(saved),
  });
  const [tested, setTested] = useState<Tested<V>>({ kind: "none" });
  const generation = useRef(0);
  const testing = tested.kind === "testing";
  const configured = saved !== null;
  const latest =
    tested.kind === "tested" ? (tested.verdict ?? undefined) : configured ? query.data : undefined;
  const check: ConnectionCheck =
    testing || (tested.kind === "none" && configured && query.isPending)
      ? { state: "checking" }
      : latest === undefined
        ? { state: "unset" }
        : { state: "probed", result: latest.result };
  const test = async (run: () => Promise<V | null>) => {
    const started = generation.current;
    setTested({ kind: "testing" });
    const verdict = await run();
    if (generation.current === started) {
      setTested({ kind: "tested", verdict });
    }
  };
  const reset = () => {
    generation.current += 1;
    setTested({ kind: "none" });
  };
  return { check, latest, testing, test, reset };
}
