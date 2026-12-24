import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { useCopy } from "@/hooks/useCopy";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("says a value is copied for two seconds after the last copy", async () => {
  vi.useFakeTimers();
  vi.stubGlobal("navigator", { clipboard: { writeText: () => Promise.resolve() } });
  const { result } = renderHook(() => useCopy("tok_abc123"));
  const copiedAfter = (ms: number) => {
    act(() => {
      vi.advanceTimersByTime(ms);
    });
    return result.current.copied;
  };

  await act(() => result.current.copy());
  const beforeTheSecond = copiedAfter(1_500);
  await act(() => result.current.copy());

  expect([beforeTheSecond, copiedAfter(1_500), copiedAfter(600)]).toEqual([true, true, false]);
});
