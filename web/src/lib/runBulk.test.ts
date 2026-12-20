import { describe, expect, it, vi } from "vitest";

import { runBulk } from "@/lib/runBulk";

describe("runBulk", () => {
  it("returns all ids as succeeded when every action resolves", async () => {
    const applied: number[] = [];
    const result = await runBulk<number>({
      ids: [1, 2, 3],
      action: async (id) => {
        applied.push(id);
      },
    });
    expect(result.succeeded.sort()).toEqual([1, 2, 3]);
    expect(result.failed).toEqual([]);
    expect(applied.sort()).toEqual([1, 2, 3]);
  });

  it("does not stop at a failure: the other items still apply, and the failure is reported", async () => {
    const applied: number[] = [];
    const result = await runBulk<number>({
      ids: [1, 2, 3, 4],
      action: async (id) => {
        if (id === 2) {
          throw new Error("boom on 2");
        }
        applied.push(id);
      },
    });

    expect(applied.sort()).toEqual([1, 3, 4]);
    expect(result.succeeded.sort()).toEqual([1, 3, 4]);
    expect(result.failed).toEqual([{ id: 2, error: new Error("boom on 2") }]);
  });

  it("runs at most five actions at a time", async () => {
    const waiting: (() => void)[] = [];
    let peak = 0;
    const action = (): Promise<void> =>
      new Promise((resolve) => {
        waiting.push(resolve);
        peak = Math.max(peak, waiting.length);
      });

    const run = runBulk<number>({
      ids: Array.from({ length: 12 }, (_, i) => i),
      action,
    });
    let finished = 0;
    while (finished < 12) {
      await vi.waitFor(() => expect(waiting.length).toBeGreaterThan(0));
      const next = waiting.shift();
      next?.();
      finished += 1;
    }
    await run;
    expect(peak).toBe(5);
  });

  it("handles an empty id list", async () => {
    const result = await runBulk<number>({ ids: [], action: async () => {} });
    expect(result).toEqual({ succeeded: [], failed: [] });
  });
});
