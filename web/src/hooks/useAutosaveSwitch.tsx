/**
 * useAutosaveSwitch. A settings switch that saves the moment it is
 * toggled: optional confirm, optimistic display, a queued write, an Undo toast.
 *
 * Every write to one backend row shares a mutation `scope`, so writes to that
 * row run one at a time. `whole-row` writes re-GET the row through the API
 * right before the PUT, so a whole-row PUT echoes the server's current hidden
 * fields rather than a stale cached copy.
 *
 * The display is `pending ?? read(cache)` and the hook never writes the query
 * cache: query-core runs `onMutate` before a scoped mutation waits for its turn,
 * so a snapshot taken there by a queued write would capture the previous write's
 * optimistic value and a rollback would restore the wrong state. Instead each
 * request takes a sequence number; only the latest one, once settled, refetches
 * the row and clears `pending`, so an earlier failure cannot flip the switch back.
 * If that refetch fails after a successful write, the cache still holds the row
 * from before the write, so `pending` stays shown until newer row data lands.
 *
 * The caller owns the query that fills `rowKey`. This hook only reads that
 * cache entry: a second `useQuery` observer on the same key would overwrite the
 * query's options (and its `queryFn`) with its own, breaking the caller's refetch.
 */
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { useMutation, useQueryClient, type QueryKey } from "@tanstack/react-query";
import { toast } from "sonner";

import { lowerFirst } from "@/lib/format";
import {
  ConfirmCancelledError,
  useConfirmDialog,
  type ConfirmOptions,
} from "@/components/primitives/confirm-dialog";

type UnsupportedOption =
  | "deleteShape"
  | "checkboxLabel"
  | "checkboxDefault"
  | "extraCheckboxLabel"
  | "action"
  | "returnFocus";

// A switch's confirm cannot offer checkboxes, since nothing would act on their answers. It cannot run its own write either: the switch writes through its queued mutation once the confirm resolves, and a second write inside the dialog would jump that queue.
type SwitchConfirm = Omit<ConfirmOptions, UnsupportedOption> &
  Partial<Record<UnsupportedOption, never>>;

export type ConfirmSpec = SwitchConfirm | (() => Promise<SwitchConfirm>);

export type AutosaveWrite<TServer> =
  | {
      kind: "whole-row";
      /** MUST call the API directly, never the query cache. */
      fetchFresh: () => Promise<TServer>;
      write: (fresh: TServer, next: boolean) => Promise<unknown>;
    }
  | {
      kind: "partial";
      write: (next: boolean) => Promise<unknown>;
    };

export interface UseAutosaveSwitchOptions<TServer> {
  id: string;
  label: string;
  rowKey: QueryKey;
  read: (cached: TServer) => boolean;
  persist: AutosaveWrite<TServer>;
  confirm?: { enable?: ConfirmSpec; disable?: ConfirmSpec };
}

export type AutosaveStatus = "idle" | "saving" | "saved" | "error";

export interface AutosaveSwitchState {
  checked: boolean | undefined;
  disabled: boolean;
  onCheckedChange: (next: boolean) => void;
  status: AutosaveStatus;
  statusText: string;
  confirmDialog: React.ReactNode;
}

const STATUS_TEXT: Record<Exclude<AutosaveStatus, "error">, string> = {
  idle: "",
  saving: "Saving…",
  saved: "Saved",
};

const SAVE_FAILED = "Couldn't save";
const CONFIRM_FAILED = "Nothing changed, the confirmation couldn't be prepared";
const UNDO_NEEDS_SWITCH = "Not undone, open the setting to change it back";

function causeOf(error: unknown): string | undefined {
  return error instanceof Error && error.message !== "" ? error.message : undefined;
}

interface Pending {
  value: boolean;
  /**
   * Set when the write succeeded but the refetch after it failed: the cache
   * still holds the row from before the write, so the saved value shows until
   * the row's data is newer than this `dataUpdatedAt`.
   */
  heldOver?: number;
}

export function useAutosaveSwitch<TServer>({
  id,
  label,
  rowKey,
  read,
  persist,
  confirm,
}: UseAutosaveSwitchOptions<TServer>): AutosaveSwitchState {
  const queryClient = useQueryClient();
  const subscribe = useCallback(
    (onChange: () => void) => queryClient.getQueryCache().subscribe(onChange),
    [queryClient],
  );
  const data = useSyncExternalStore(subscribe, () => queryClient.getQueryData<TServer>(rowKey));
  const dataUpdatedAt = useSyncExternalStore(
    subscribe,
    () => queryClient.getQueryState(rowKey)?.dataUpdatedAt ?? 0,
  );
  const [pending, setPending] = useState<Pending | null>(null);
  const [status, setStatus] = useState<AutosaveStatus>("idle");
  const [errorText, setErrorText] = useState("");
  const latestSeq = useRef(0);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // A failure shows on the switch's row while it is on screen; an Undo fired from
  // its toast after the row is gone has no row, so it toasts the failure instead.
  const fail = (what: string, error: unknown) => {
    const cause = causeOf(error);
    if (mounted.current) {
      setErrorText(cause === undefined ? `${what}.` : `${what}: ${cause}`);
    } else {
      toast.error(`${label}: ${lowerFirst(what)}`, {
        description: cause,
      });
    }
  };
  const { confirm: askConfirm, dialog } = useConfirmDialog();

  const mutation = useMutation({
    scope: { id: rowKey.join(":") },
    mutationFn: async (next: boolean) => {
      if (persist.kind === "whole-row") {
        const fresh = await persist.fetchFresh();
        return persist.write(fresh, next);
      }
      return persist.write(next);
    },
  });

  const confirmed = async (next: boolean): Promise<boolean> => {
    const spec = next ? confirm?.enable : confirm?.disable;
    if (!spec) {
      return true;
    }
    // The confirm dialog renders with the switch, so an Undo fired from its toast after
    // the switch left the screen could never be confirmed.
    if (!mounted.current) {
      fail(UNDO_NEEDS_SWITCH, undefined);
      return false;
    }
    try {
      await askConfirm(typeof spec === "function" ? { title: label, load: spec } : spec);
      return true;
    } catch (error) {
      if (!(error instanceof ConfirmCancelledError)) {
        fail(CONFIRM_FAILED, error);
        setStatus("error");
      }
      return false;
    }
  };

  const request = async (next: boolean, undoable: boolean) => {
    if (!(await confirmed(next))) {
      return;
    }
    const seq = ++latestSeq.current;
    setPending({ value: next });
    setStatus("saving");
    let failed = false;
    try {
      await mutation.mutateAsync(next);
      if (undoable) {
        toast(`${label}: ${next ? "on" : "off"}`, {
          id,
          // Fire-and-forget is safe: request catches every failure and reports it.
          action: { label: "Undo", onClick: () => void request(!next, false) },
        });
      }
    } catch (error) {
      failed = true;
      fail(SAVE_FAILED, error);
    }
    if (seq !== latestSeq.current) {
      return;
    }
    let refetched = true;
    try {
      await queryClient.invalidateQueries({ queryKey: rowKey }, { throwOnError: true });
    } catch {
      refetched = false;
    }
    if (seq !== latestSeq.current) {
      return;
    }
    setPending(
      failed || refetched
        ? null
        : { value: next, heldOver: queryClient.getQueryState(rowKey)?.dataUpdatedAt ?? 0 },
    );
    setStatus(failed ? "error" : "saved");
  };

  const cached = data === undefined ? undefined : read(data);
  const checked =
    pending !== null && (pending.heldOver === undefined || dataUpdatedAt <= pending.heldOver)
      ? pending.value
      : cached;

  return {
    checked,
    disabled: checked === undefined,
    // Fire-and-forget is safe: request catches every failure and reports it.
    onCheckedChange: (next) => void request(next, true),
    status,
    statusText: status === "error" ? errorText : STATUS_TEXT[status],
    confirmDialog: dialog,
  };
}
