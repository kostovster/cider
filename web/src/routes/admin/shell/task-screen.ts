import { createContext, useContext, useLayoutEffect } from "react";

/** Lets a route tell the admin shell it is a task screen; the shell owns the flag. */
export const TaskScreenContext = createContext<(taskScreen: boolean) => void>(() => undefined);

/**
 * Marks the calling route a task screen while it is mounted: the shell hides
 * the phone tab bar, and the route draws its own sticky action bar instead.
 */
export function useTaskScreen(): void {
  const setTaskScreen = useContext(TaskScreenContext);
  useLayoutEffect(() => {
    setTaskScreen(true);
    return () => setTaskScreen(false);
  }, [setTaskScreen]);
}
