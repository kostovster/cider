import { afterEach, describe, expect, it, vi } from "vitest";
import { act, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { http, HttpResponse } from "msw";
import { toast } from "sonner";

import { RestartBanner, RestartWaitProvider } from "@/components/blocks/restart-banner";
import { useRestarting, useSaveThenRestart } from "@/components/blocks/restart-wait";
import { queryKeys } from "@/lib/queryKeys";
import { server } from "@/test/server";

function readyAnswering(...answers: (string | number)[]): void {
  let call = 0;
  server.use(
    http.get("/ready", () => {
      const answer = answers[Math.min(call, answers.length - 1)];
      call += 1;
      return typeof answer === "number"
        ? new HttpResponse(null, { status: answer })
        : HttpResponse.json({ status: "ready", boot_id: answer });
    }),
  );
}

function Saver({ put }: { put: () => Promise<string> }) {
  const restart = useSaveThenRestart();
  const restarting = useRestarting();
  return (
    <>
      <RestartBanner />
      <output aria-label="Locked">{restarting ? "locked" : "open"}</output>
      <button type="button" onClick={() => void restart(put).catch(() => {})}>
        Save
      </button>
    </>
  );
}

function Reader({ reads }: { reads: string[] }) {
  useQuery({
    queryKey: queryKeys.connectionCheck("plex", {}),
    queryFn: () => reads.push("check"),
  });
  useQuery({ queryKey: ["row"], queryFn: () => reads.push("row") });
  return null;
}

function renderSaver(put: () => Promise<string>) {
  const reads: string[] = [];
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RestartWaitProvider>
        <Saver put={put} />
        <Reader reads={reads} />
      </RestartWaitProvider>
    </QueryClientProvider>,
  );
  return { reads };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("RestartBanner", () => {
  it("shows the restart after the save, counts the seconds, then re-reads every query and toasts cider is back", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: false });
    const success = vi.spyOn(toast, "success");
    readyAnswering("old", 502, 502, 502, 502, "new");
    const { reads } = renderSaver(() => Promise.resolve("saved"));

    expect(screen.queryByText("Saved. Restarting cider…")).not.toBeInTheDocument();
    await act(async () => {
      screen.getByRole("button", { name: "Save" }).click();
      await vi.advanceTimersByTimeAsync(10);
    });
    expect(screen.getByText("Saved. Restarting cider…")).toBeInTheDocument();
    expect(screen.getByText("Reconnecting · 0 s")).toBeInTheDocument();
    expect(screen.getByLabelText("Locked")).toHaveTextContent("locked");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    expect(screen.getByText("Reconnecting · 2 s")).toBeInTheDocument();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    expect(screen.queryByText("Saved. Restarting cider…")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Locked")).toHaveTextContent("open");
    // A connection check probes the row it reads, so it re-probes after the rows.
    expect(reads).toEqual(["check", "row", "row", "check"]);
    expect(success).toHaveBeenCalledWith("cider is back");
  });

  it("shows nothing and toasts nothing when the save is refused", async () => {
    const success = vi.spyOn(toast, "success");
    readyAnswering("old");
    renderSaver(() => Promise.reject(new Error("refused")));

    await act(async () => {
      screen.getByRole("button", { name: "Save" }).click();
      await Promise.resolve();
    });

    expect(screen.queryByText("Saved. Restarting cider…")).not.toBeInTheDocument();
    expect(screen.getByLabelText("Locked")).toHaveTextContent("open");
    expect(success).not.toHaveBeenCalled();
  });
});
