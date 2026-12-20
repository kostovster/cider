import { afterEach, describe, expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";

import { ApiError } from "@/lib/api";
import { ConfirmCancelledError } from "@/components/primitives/confirm-dialog";
import { useConnectionTests } from "./connection-test";

interface Row {
  id: number;
  name: string;
}

const ROW: Row = { id: 7, name: "Zamunda" };

function renderTests() {
  const refresh = vi.fn(() => Promise.resolve());
  const hook = renderHook(() =>
    useConnectionTests<Row>({
      run: () => Promise.resolve({ status: "unhealthy", detail: "Bad key" }),
      refresh,
      passed: (row) => `${row.name} answered`,
    }),
  );
  return { hook, refresh };
}

const failed = () => Promise.reject(new ApiError(409, "conflict", "Zamunda is in use."));

describe("useConnectionTests().write", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("keeps a failed action's error under its row, with its fallback", async () => {
    const { hook } = renderTests();
    const error = new ApiError(409, "conflict", "Zamunda is in use.");

    await act(() => hook.result.current.write(ROW.id, () => Promise.reject(error), "Couldn't."));

    expect(hook.result.current.note(ROW.id)).toEqual({
      kind: "error",
      error,
      fallback: "Couldn't.",
    });
  });

  it("clears the row's note before the action unless told not to", async () => {
    const { hook } = renderTests();
    await act(() => hook.result.current.write(ROW.id, failed, "First."));

    await act(() => hook.result.current.write(ROW.id, () => Promise.resolve(), "Second."));
    expect(hook.result.current.note(ROW.id)).toBeUndefined();

    await act(() => hook.result.current.write(ROW.id, failed, "Third."));
    await act(() =>
      hook.result.current.write(ROW.id, () => Promise.resolve(), "Fourth.", { clearFirst: false }),
    );
    expect(hook.result.current.note(ROW.id)).toMatchObject({ kind: "error", fallback: "Third." });
  });

  it("notes nothing when the action's confirm was cancelled", async () => {
    const { hook } = renderTests();

    await act(() =>
      hook.result.current.write(
        ROW.id,
        () => Promise.reject(new ConfirmCancelledError()),
        "Couldn't.",
      ),
    );

    expect(hook.result.current.note(ROW.id)).toBeUndefined();
  });

  it("refreshes the list however the action ends", async () => {
    const { hook, refresh } = renderTests();

    await act(() => hook.result.current.write(ROW.id, () => Promise.resolve(), "Couldn't."));
    await act(() => hook.result.current.write(ROW.id, failed, "Couldn't."));
    await act(() =>
      hook.result.current.write(
        ROW.id,
        () => Promise.reject(new ConfirmCancelledError()),
        "Couldn't.",
      ),
    );

    expect(refresh).toHaveBeenCalledTimes(3);
  });
});
