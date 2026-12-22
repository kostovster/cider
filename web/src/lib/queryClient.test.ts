import { focusManager, QueryObserver, type QueryClient } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ApiError } from "@/lib/api";
import { createAppQueryClient } from "@/lib/queryClient";
import { RequestApiError } from "@/lib/requestApi";

function observe(client: QueryClient, queryKey: readonly string[]) {
  client.mount();
  const queryFn = vi.fn(() => Promise.resolve("data"));
  const stop = new QueryObserver(client, { queryKey, queryFn }).subscribe(() => undefined);
  const unsubscribe = () => {
    stop();
    client.unmount();
  };
  return { queryFn, unsubscribe };
}

async function refocusAfter(ms: number): Promise<void> {
  focusManager.setFocused(false);
  await vi.advanceTimersByTimeAsync(ms);
  focusManager.setFocused(true);
  await vi.advanceTimersByTimeAsync(0);
}

describe("createAppQueryClient", () => {
  afterEach(() => {
    focusManager.setFocused(undefined);
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("re-reads an admin query that is over 30 s old when the window regains focus", async () => {
    vi.useFakeTimers();
    const { queryFn, unsubscribe } = observe(createAppQueryClient(), ["home"]);
    await vi.advanceTimersByTimeAsync(0);

    await refocusAfter(29_000);
    expect(queryFn, "a 29 s old read is still fresh").toHaveBeenCalledTimes(1);

    await refocusAfter(2_000);
    expect(queryFn, "a 31 s old read is re-read on focus").toHaveBeenCalledTimes(2);
    unsubscribe();
  });

  it("keeps a request-portal query fresh for 5 minutes and never re-reads it on focus", async () => {
    vi.useFakeTimers();
    const { queryFn, unsubscribe } = observe(createAppQueryClient(), ["request", "me"]);
    await vi.advanceTimersByTimeAsync(0);

    await refocusAfter(6 * 60_000);

    expect(queryFn).toHaveBeenCalledTimes(1);
    unsubscribe();
  });

  it("keeps a read nothing shows for 30 minutes, for a page gone back to", async () => {
    vi.useFakeTimers();
    const client = createAppQueryClient();
    const { unsubscribe } = observe(client, ["movies"]);
    await vi.advanceTimersByTimeAsync(0);
    unsubscribe();

    await vi.advanceTimersByTimeAsync(29 * 60_000);
    expect(client.getQueryData(["movies"])).toBe("data");
    await vi.advanceTimersByTimeAsync(2 * 60_000);
    expect(client.getQueryData(["movies"])).toBeUndefined();
  });

  it("retries a failed query once before surfacing the error", async () => {
    vi.useFakeTimers();
    const queryFn = vi.fn(() => Promise.reject(new ApiError(500, "internal", "boom")));
    const settled = createAppQueryClient()
      .fetchQuery({ queryKey: ["probe"], queryFn })
      .catch((error: unknown) => error);

    await vi.runAllTimersAsync();

    expect(await settled).toBeInstanceOf(ApiError);
    expect(queryFn).toHaveBeenCalledTimes(2);
  });

  it("never retries a 404, whose resource asking again cannot bring back", async () => {
    const queryFn = vi.fn(() => Promise.reject(new ApiError(404, "not_found", "not found")));

    await expect(
      createAppQueryClient().fetchQuery({ queryKey: ["probe"], queryFn }),
    ).rejects.toBeInstanceOf(ApiError);
    expect(queryFn).toHaveBeenCalledTimes(1);
  });

  it("never retries a 409, whose settled state asking again cannot change", async () => {
    const queryFn = vi.fn(() => Promise.reject(new ApiError(409, "conflict", "already decided")));

    await expect(
      createAppQueryClient().fetchQuery({ queryKey: ["probe"], queryFn }),
    ).rejects.toBeInstanceOf(ApiError);
    expect(queryFn).toHaveBeenCalledTimes(1);
  });

  it("never retries a request-portal 409 either", async () => {
    const queryFn = vi.fn(() => Promise.reject(new RequestApiError(409, "conflict", "conflict")));

    await expect(
      createAppQueryClient().fetchQuery({ queryKey: ["probe"], queryFn }),
    ).rejects.toBeInstanceOf(RequestApiError);
    expect(queryFn).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["the admin app", new ApiError(503, "unavailable", "movie library disabled")],
    ["the request portal", new RequestApiError(503, "unavailable", "movie library disabled")],
  ])("never retries a library that is off, in %s", async (_side, error) => {
    const queryFn = vi.fn(() => Promise.reject(error));

    await expect(createAppQueryClient().fetchQuery({ queryKey: ["probe"], queryFn })).rejects.toBe(
      error,
    );
    expect(queryFn).toHaveBeenCalledTimes(1);
  });

  it("never retries a request-portal 404 either", async () => {
    const queryFn = vi.fn(() => Promise.reject(new RequestApiError(404, "not_found", "not found")));

    await expect(
      createAppQueryClient().fetchQuery({ queryKey: ["probe"], queryFn }),
    ).rejects.toBeInstanceOf(RequestApiError);
    expect(queryFn).toHaveBeenCalledTimes(1);
  });
});
