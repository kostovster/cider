import { act, renderHook } from "@testing-library/react";
import { expect, it, vi } from "vitest";

import { nextSearchWords } from "@/lib/movieMeta";
import { useMinuteTick } from "@/hooks/useMinuteTick";

it("words a time that has passed as the minute it names begins, and stops once unmounted", () => {
  vi.useFakeTimers({ now: new Date("2026-12-23T14:10:30") });
  const at = new Date("2026-12-23T14:12:00").toISOString();
  const { result, unmount } = renderHook(() => {
    useMinuteTick();
    return nextSearchWords(at);
  });

  act(() => {
    vi.advanceTimersByTime(89_999);
  });
  const before = result.current;
  act(() => {
    vi.advanceTimersByTime(1);
  });
  const after = result.current;
  unmount();

  expect([before, after, vi.getTimerCount()]).toEqual(["next search 14:12", "next search soon", 0]);
});
