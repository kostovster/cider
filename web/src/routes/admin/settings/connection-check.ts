import { useRef, useState } from "react";
import { skipToken, useQuery } from "@tanstack/react-query";

import { ApiError, isLocalNetworkRefusal } from "@/lib/api";
import { asksForHome, refusedAtHome, type ProbeResult } from "@/lib/normalizeProbe";
import { queryKeys, type ConnectionTarget } from "@/lib/queryKeys";
import type { ConnectionCheck } from "@/lib/status";

/** The reason a failed check gives, for a row's reason line; none for any other check. */
export function checkReason(check: ConnectionCheck): string | undefined {
  return check.state === "probed" && !check.result.ok
    ? (check.result.detail ?? check.result.message)
    : undefined;
}

/** Whether only the local-network switch keeps cider from the checked server. */
export function checkAsksForHome(check: ConnectionCheck): boolean {
  return check.state === "probed" && asksForHome(check.result);
}

/** A server row's reason line: none while its open pane asks to allow the home network. */
export function rowReason(check: ConnectionCheck, pane: { open: boolean }): string | undefined {
  return pane.open && checkAsksForHome(check) ? undefined : checkReason(check);
}

const ALLOW_FIRST = "Allow your home network first.";

/**
 * Runs a media server's `save`. One refused because the server is on the home network hands
 * its verdict to `onAsk` and fails with a plain sentence.
 */
export async function saveOrAsk<T>(
  save: () => Promise<T>,
  onAsk: (result: ProbeResult) => void,
): Promise<T> {
  try {
    return await save();
  } catch (err) {
    if (err instanceof ApiError && isLocalNetworkRefusal(err)) {
      onAsk(refusedAtHome(err));
      throw new ApiError(err.status, err.code, ALLOW_FIRST);
    }
    throw err;
  }
}

/** A refused save's message, gone once the home network it waited for no longer stops the check. */
export function standingError(saveError: string | null, check: ConnectionCheck): string | null {
  return saveError === ALLOW_FIRST && !checkAsksForHome(check) ? null : saveError;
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

/** What a media server's check found at the address it asked. */
export interface ServerProbed extends Probed {
  readonly url: string;
}

type Tested<V> =
  | { readonly kind: "none" }
  | { readonly kind: "testing" }
  | { readonly kind: "tested"; readonly verdict: V | null; readonly stoppedSave: boolean };

/**
 * A connection's state on Settings › Media servers: what is saved is probed
 * when the page opens and again whenever the saved row changes. `test`'s
 * verdict for the form as typed (`null`, for a form with nothing to probe,
 * reads as unset), or the one a refused save gives `saveRefused`, stands until
 * the next Test or `reset`; a Test still running then is dropped. `test`
 * answers the verdict it shows, `null` for a dropped one. `runAgain` runs what
 * the shown verdict refused, the save or the Test.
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
  const test = async (run: () => Promise<V | null>): Promise<V | null> => {
    const started = generation.current;
    setTested({ kind: "testing" });
    const verdict = await run();
    if (generation.current !== started) {
      return null;
    }
    setTested({ kind: "tested", verdict, stoppedSave: false });
    return verdict;
  };
  const saveRefused = (verdict: V) => {
    generation.current += 1;
    setTested({ kind: "tested", verdict, stoppedSave: true });
  };
  const reset = () => {
    generation.current += 1;
    setTested({ kind: "none" });
  };
  const runAgain = ({ save, retest }: { save: () => void; retest: () => void }) => {
    if (tested.kind === "tested" && tested.stoppedSave) {
      reset();
      save();
    } else {
      retest();
    }
  };
  return { check, latest, testing, test, saveRefused, reset, runAgain };
}
