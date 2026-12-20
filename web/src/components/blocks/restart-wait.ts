import { createContext, useContext } from "react";

export interface RestartWait {
  /** Epoch ms when the save was accepted and cider began restarting, or `null`. */
  readonly since: number | null;
  readonly saveThenRestart: <T>(put: () => Promise<T>) => Promise<T>;
}

/** The restart wait the nearest provider holds; `null` outside one. */
export const RestartWaitContext = createContext<RestartWait | null>(null);

/** The nearest restart wait; throws, naming `caller`, outside a provider. */
export function useRestartWait(caller: string): RestartWait {
  const wait = useContext(RestartWaitContext);
  if (wait === null) {
    throw new Error(`${caller} must be used inside a RestartWaitProvider`);
  }
  return wait;
}

/** Saves through `put`, then resolves once cider is back; the nearest banner shows the wait. */
export function useSaveThenRestart(): RestartWait["saveThenRestart"] {
  return useRestartWait("useSaveThenRestart").saveThenRestart;
}

/** Whether cider is restarting after a save made inside the nearest provider. */
export function useRestarting(): boolean {
  return useRestartWait("useRestarting").since !== null;
}
