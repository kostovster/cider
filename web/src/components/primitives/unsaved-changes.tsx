/* eslint-disable react-refresh/only-export-components -- a context module legitimately co-locates its provider, the hooks that read it and the bypass flag */
/**
 * Unsaved-changes guard. One `UnsavedChangesProvider` sits at
 * the root. Each dirty source (a settings form, an editor dialog, the password
 * form) registers under a frozen `GuardId`; while any of them is dirty, a
 * navigation that changes the pathname asks "Discard unsaved changes?" and the
 * tab warns before unload. Hash and search changes never block.
 *
 * The router supports one blocker at a time, so the blocker only exists while
 * something is dirty: a page that holds its own `useBlocker` is untouched while
 * every form is clean.
 *
 * Navigations the app forces (logout, auth guards, the password-change
 * redirect) go through `useForcedNavigate` / `<ForcedNavigate>`: they discard
 * every registration and carry a bypass flag the blocker honours on that
 * navigation only, never on a later Back/Forward onto the entry.
 */
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  Navigate,
  NavigationType,
  useBlocker,
  useNavigate,
  type Blocker,
  type BlockerFunction,
  type To,
} from "react-router";

import { useConfirmDialog } from "@/components/primitives/confirm-dialog";
import type { GuardId } from "@/routes/admin/settings/sections";

export type { GuardId };

export const BYPASS_UNSAVED_GUARD = "bypassUnsavedGuard" as const;

const BYPASS_STATE = { [BYPASS_UNSAVED_GUARD]: true } as const;

export interface DirtySource {
  id: GuardId;
  label: string;
}

interface Registration {
  label: string;
  isDirty: boolean;
  /** Set by `discardAll`; cleared once the source reports clean again. */
  discarded: boolean;
}

interface Registry {
  register: (id: GuardId) => void;
  update: (id: GuardId, label: string, isDirty: boolean) => void;
  unregister: (id: GuardId) => void;
  discard: (id: GuardId) => void;
  discardAll: () => void;
}

const RegistryContext = createContext<Registry | null>(null);
const DirtyContext = createContext<readonly DirtySource[]>([]);

function dirtySources(registrations: ReadonlyMap<GuardId, Registration>): DirtySource[] {
  return [...registrations]
    .filter(([, r]) => r.isDirty && !r.discarded)
    .map(([id, r]) => ({ id, label: r.label }));
}

function sameSources(a: readonly DirtySource[], b: readonly DirtySource[]): boolean {
  return (
    a.length === b.length &&
    a.every((source, i) => source.id === b[i]?.id && source.label === b[i]?.label)
  );
}

function isBypass(state: unknown): boolean {
  return (
    typeof state === "object" &&
    state !== null &&
    BYPASS_UNSAVED_GUARD in state &&
    state[BYPASS_UNSAVED_GUARD] === true
  );
}

// A POP restores the state of the entry it lands on, so a Back/Forward onto an
// entry a forced navigation pushed would otherwise carry that bypass too.
const shouldBlock: BlockerFunction = ({ currentLocation, nextLocation, historyAction }) =>
  currentLocation.pathname !== nextLocation.pathname &&
  (historyAction === NavigationType.Pop || !isBypass(nextLocation.state));

async function settleBlocked(blocker: Blocker, ask: () => Promise<unknown>): Promise<void> {
  if (blocker.state !== "blocked") {
    return;
  }
  try {
    await ask();
  } catch {
    blocker.reset();
    return;
  }
  blocker.proceed();
}

function NavigationGuard({ labels, blockWhen }: { labels: string; blockWhen: BlockerFunction }) {
  const blocker = useBlocker(blockWhen);
  const { confirm, dialog } = useConfirmDialog();

  useEffect(() => {
    void settleBlocked(blocker, () =>
      confirm({
        title: "Discard unsaved changes?",
        description: `You have unsaved changes in: ${labels}.`,
        cancelLabel: "Keep editing",
        confirmLabel: "Discard and leave",
      }),
    );
  }, [blocker, confirm, labels]);

  useEffect(() => {
    const warn = (event: BeforeUnloadEvent) => {
      event.preventDefault();
    };
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, []);

  return dialog;
}

export function UnsavedChangesProvider({ children }: { children: ReactNode }) {
  const registrations = useRef(new Map<GuardId, Registration>());
  const [dirty, setDirty] = useState<readonly DirtySource[]>([]);

  // Reads the registry, not `dirty`: the guard stays mounted until `dirty`
  // re-renders, so a redirect the destination issues right after a confirmed
  // leave (the source already unregistered) would otherwise be blocked and
  // then dropped when the guard unmounts.
  const blocksWhileDirty = useCallback<BlockerFunction>(
    (args) => shouldBlock(args) && dirtySources(registrations.current).length > 0,
    [],
  );

  const registry = useMemo<Registry>(() => {
    const entries = registrations.current;
    const publish = () => {
      const next = dirtySources(entries);
      setDirty((prev) => (sameSources(prev, next) ? prev : next));
    };
    return {
      register: (id) => {
        if (entries.has(id)) {
          throw new Error(`Duplicate unsaved-changes registration: ${id}`);
        }
        entries.set(id, { label: "", isDirty: false, discarded: false });
      },
      update: (id, label, isDirty) => {
        const current = entries.get(id);
        if (!current) {
          throw new Error(`Unsaved-changes update for an unregistered source: ${id}`);
        }
        entries.set(id, { label, isDirty, discarded: current.discarded && isDirty });
        publish();
      },
      unregister: (id) => {
        entries.delete(id);
        publish();
      },
      discard: (id) => {
        const current = entries.get(id);
        if (!current) {
          throw new Error(`Unsaved-changes discard for an unregistered source: ${id}`);
        }
        entries.set(id, { ...current, discarded: current.isDirty });
        publish();
      },
      discardAll: () => {
        for (const [id, registration] of entries) {
          if (registration.isDirty) {
            entries.set(id, { ...registration, discarded: true });
          }
        }
        publish();
      },
    };
  }, []);

  return (
    <RegistryContext.Provider value={registry}>
      <DirtyContext.Provider value={dirty}>
        {children}
        {dirty.length > 0 ? (
          <NavigationGuard
            labels={dirty.map((source) => source.label).join(", ")}
            blockWhen={blocksWhileDirty}
          />
        ) : null}
      </DirtyContext.Provider>
    </RegistryContext.Provider>
  );
}

function useRegistry(caller: string): Registry {
  const registry = useContext(RegistryContext);
  if (!registry) {
    throw new Error(`${caller} must be used within UnsavedChangesProvider`);
  }
  return registry;
}

function useRegistration(
  registry: Registry | null,
  id: GuardId | undefined,
  label: string,
  isDirty: boolean,
): () => void {
  useEffect(() => {
    if (!registry || id === undefined) {
      return;
    }
    registry.register(id);
    return () => registry.unregister(id);
  }, [registry, id]);

  useEffect(() => {
    if (!registry || id === undefined) {
      return;
    }
    registry.update(id, label, isDirty);
  }, [registry, id, label, isDirty]);

  return useCallback(() => {
    if (registry && id !== undefined) {
      registry.discard(id);
    }
  }, [registry, id]);
}

/**
 * Registers one dirty source for as long as the caller is mounted. Throws
 * outside the provider, and (from its effect) on an id already registered.
 */
export function useDirtyRegistration(id: GuardId, label: string, isDirty: boolean): void {
  useRegistration(useRegistry("useDirtyRegistration"), id, label, isDirty);
}

/**
 * `useDirtyRegistration` for sources that register only sometimes: without an
 * `id` it registers nothing and works outside the provider. The returned
 * function discards the source, like `discardAll` does for every source: it
 * stops counting as dirty until it next reports clean.
 */
export function useOptionalDirtyRegistration(
  id: GuardId | undefined,
  label: string,
  isDirty: boolean,
): () => void {
  const registry = useContext(RegistryContext);
  if (id !== undefined && !registry) {
    throw new Error("useDirtyRegistration must be used within UnsavedChangesProvider");
  }
  return useRegistration(registry, id, label, isDirty);
}

export function useUnsavedChanges(): {
  dirty: ReadonlyArray<DirtySource>;
  hasDirty: boolean;
  isDirty: (id: GuardId) => boolean;
  discardAll: () => void;
} {
  const { discardAll } = useRegistry("useUnsavedChanges");
  const dirty = useContext(DirtyContext);
  return {
    dirty,
    hasDirty: dirty.length > 0,
    isDirty: (id) => dirty.some((source) => source.id === id),
    discardAll,
  };
}

type ForcedState = Record<string, unknown>;

function withBypass(state: ForcedState | undefined): ForcedState {
  return { ...state, ...BYPASS_STATE };
}

/**
 * For navigations the app forces: discards every registration, then navigates
 * past the guard. `state` reaches the destination alongside the bypass flag.
 */
export function useForcedNavigate(): (
  to: To,
  opts?: { replace?: boolean; state?: ForcedState },
) => void {
  const { discardAll } = useRegistry("useForcedNavigate");
  const navigate = useNavigate();
  return useCallback(
    (to, opts) => {
      discardAll();
      void navigate(to, { replace: opts?.replace ?? false, state: withBypass(opts?.state) });
    },
    [discardAll, navigate],
  );
}

/** Drop-in for `<Navigate>` in auth guards, with the same bypass as `useForcedNavigate`. */
export function ForcedNavigate({
  to,
  replace = false,
  state,
}: {
  to: To;
  replace?: boolean;
  state?: ForcedState;
}) {
  const { discardAll } = useRegistry("ForcedNavigate");
  useEffect(() => discardAll(), [discardAll]);
  return <Navigate to={to} replace={replace} state={withBypass(state)} />;
}
