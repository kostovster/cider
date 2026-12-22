import { useRef, useState } from "react";
import { toast } from "sonner";

import type { ProbeResult } from "@/lib/api";
import { runProbe } from "@/lib/normalizeProbe";
import type { ConnectionNote } from "@/components/blocks/connection-row";
import { ConfirmCancelledError } from "@/components/primitives/confirm-dialog";

interface Connection {
  readonly id: number;
  readonly name: string;
}

interface ConnectionTests<T extends Connection> {
  readonly test: (target: T) => Promise<void>;
  readonly isTesting: (id: number) => boolean;
  /** What the last test of, or action on, the connection found wrong. */
  readonly note: (id: number) => ConnectionNote | undefined;
  /**
   * Runs a row action: clears the row's note first unless `clearFirst` is false, keeps a
   * failure under the row as `failure` (a cancelled confirm is no failure), and refreshes the
   * list however it ends.
   */
  readonly write: (
    id: number,
    run: () => Promise<unknown>,
    failure: string,
    options?: { clearFirst?: boolean },
  ) => Promise<void>;
}

/**
 * Tests connections from their rows: a pass is confirmed by a toast in `passed`'s
 * words, a failure stays under the row that failed. Every test refreshes the list,
 * since the probe stores the health it found.
 */
export function useConnectionTests<T extends Connection>({
  run,
  refresh,
  passed,
}: {
  run: (target: T) => Promise<ProbeResult>;
  refresh: () => Promise<unknown>;
  passed: (target: T) => string;
}): ConnectionTests<T> {
  const [testing, setTesting] = useState<ReadonlySet<number>>(new Set());
  const [notes, setNotes] = useState<ReadonlyMap<number, ConnectionNote>>(new Map());

  const setNote = (id: number, note: ConnectionNote | null) =>
    setNotes((current) => {
      const next = new Map(current);
      if (note === null) {
        next.delete(id);
      } else {
        next.set(id, note);
      }
      return next;
    });
  const setTestingId = (id: number, on: boolean) =>
    setTesting((current) => {
      const next = new Set(current);
      if (on) {
        next.add(id);
      } else {
        next.delete(id);
      }
      return next;
    });

  const test = async (target: T) => {
    setNote(target.id, null);
    setTestingId(target.id, true);
    const result = await runProbe(() => run(target));
    if (result.ok) {
      toast.success(passed(target));
    } else if (result.cause === "slowed") {
      setNote(target.id, { kind: "slowed", text: `${target.name} is slowed down by the site` });
    } else {
      setNote(target.id, {
        kind: "failed",
        text: `${target.name} failed the test: ${result.detail ?? result.message}`,
      });
    }
    setTestingId(target.id, false);
    await refresh();
  };

  const write: ConnectionTests<T>["write"] = async (
    id,
    action,
    failure,
    { clearFirst = true } = {},
  ) => {
    if (clearFirst) {
      setNote(id, null);
    }
    try {
      await action();
    } catch (err) {
      if (!(err instanceof ConfirmCancelledError)) {
        setNote(id, { kind: "error", error: err, fallback: failure });
      }
    } finally {
      // A write that failed may still have changed the list (a row deleted elsewhere).
      await refresh();
    }
  };

  return {
    test,
    isTesting: (id) => testing.has(id),
    note: (id) => notes.get(id),
    write,
  };
}

/** The rows' menu triggers by id, so a closing confirm can hand focus back to its row's menu. */
export function useMenuTriggers(): {
  ref: (id: number) => (trigger: HTMLButtonElement | null) => void;
  get: (id: number) => HTMLButtonElement | undefined;
} {
  const triggers = useRef(new Map<number, HTMLButtonElement>());
  return {
    ref: (id) => (trigger) => {
      if (trigger) {
        triggers.current.set(id, trigger);
      } else {
        triggers.current.delete(id);
      }
    },
    get: (id) => triggers.current.get(id),
  };
}
