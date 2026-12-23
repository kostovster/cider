import { useEffect, useReducer } from "react";

import { MS_PER_SECOND, SECS_PER_MINUTE } from "@/lib/format";

const MS_PER_MINUTE = SECS_PER_MINUTE * MS_PER_SECOND;

/**
 * Renders the caller again as each minute begins, for words that depend on the time:
 * "next search 14:12" until then, "next search soon" after.
 */
export function useMinuteTick(): void {
  const [, tick] = useReducer((ticks: number) => ticks + 1, 0);

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout>;
    const waitForNextMinute = () => {
      timer = setTimeout(
        () => {
          tick();
          waitForNextMinute();
        },
        MS_PER_MINUTE - (Date.now() % MS_PER_MINUTE),
      );
    };
    waitForNextMinute();
    return () => clearTimeout(timer);
  }, []);
}
