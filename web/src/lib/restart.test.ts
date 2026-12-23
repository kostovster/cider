import { beforeEach, describe, expect, it, vi } from "vitest";

import { readyAnswering } from "@/test/server";
import { ApiError } from "@/lib/api";
import { notePageLoad, reloadIfRestarted, RestartTimedOut, saveThenRestart } from "@/lib/restart";

describe("reloadIfRestarted", () => {
  it("leaves a page alone that cider did not answer as it loaded", async () => {
    const reload = vi.fn();
    vi.stubGlobal("location", { ...window.location, reload });
    readyAnswering(502, "now");
    notePageLoad();

    await expect(reloadIfRestarted()).resolves.toBe(false);
    expect(reload).not.toHaveBeenCalled();
    vi.unstubAllGlobals();
  });
});

describe("saveThenRestart", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  it("waits through refusals and the old boot id, then returns the saved value", async () => {
    const restarting = vi.fn();
    readyAnswering("old", 502, "old", "new");
    const put = vi.fn(() => Promise.resolve({ saved: true }));

    const waiting = saveThenRestart(put, restarting);
    await vi.advanceTimersByTimeAsync(2_000);

    await expect(waiting).resolves.toEqual({ saved: true });
    expect(put).toHaveBeenCalledTimes(1);
    expect(restarting).toHaveBeenCalledTimes(1);
  });

  it("rejects with the save's error and never reports a restart when the save fails", async () => {
    const restarting = vi.fn();
    readyAnswering("old");
    const refused = new ApiError(400, "bad_request", "the server refused the token");

    await expect(saveThenRestart(() => Promise.reject(refused), restarting)).rejects.toBe(refused);

    expect(restarting).not.toHaveBeenCalled();
  });

  it("gives up with RestartTimedOut when cider is not back within 90 seconds", async () => {
    readyAnswering("old");

    const waiting = saveThenRestart(
      () => Promise.resolve("saved"),
      () => {},
    );
    const outcome = expect(waiting).rejects.toBeInstanceOf(RestartTimedOut);
    let settled = false;
    const settle = (): void => {
      settled = true;
    };
    void waiting.then(settle, settle);
    await vi.advanceTimersByTimeAsync(89_000);
    expect(settled).toBe(false);
    await vi.advanceTimersByTimeAsync(2_000);

    await outcome;
  });
});
