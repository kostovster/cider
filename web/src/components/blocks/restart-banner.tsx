import { useEffect, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { useQueryClient, type QueryClient } from "@tanstack/react-query";
import { toast } from "sonner";

import { useLayout } from "@/hooks/useLayout";
import { MS_PER_SECOND } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { saveThenRestart } from "@/lib/restart";
import { cn } from "@/lib/utils";
import {
  RestartWaitContext,
  useRestarting,
  useRestartWait,
  type RestartWait,
} from "@/components/blocks/restart-wait";

// The connection checks probe the saved rows, so they re-probe only once the rows are re-read.
async function rereadAll(queryClient: QueryClient): Promise<void> {
  const checks = queryKeys.connectionChecks();
  await queryClient.invalidateQueries({ predicate: (query) => query.queryKey[0] !== checks[0] });
  // A changed row already started its own probe; keep it rather than start another.
  await queryClient.invalidateQueries({ queryKey: checks }, { cancelRefetch: false });
}

/**
 * Holds the wait after a save that restarts cider for the forms inside it; when
 * cider is back every query re-reads and a toast says so.
 */
export function RestartWaitProvider({ children }: { children: ReactNode }) {
  const queryClient = useQueryClient();
  const [since, setSince] = useState<number | null>(null);
  const wait: RestartWait = {
    since,
    saveThenRestart: async (put) => {
      try {
        const saved = await saveThenRestart(put, () => setSince(Date.now()));
        // rereadAll never rejects: a failed read lands in its own query.
        void rereadAll(queryClient);
        toast.success("cider is back");
        return saved;
      } finally {
        setSince(null);
      }
    },
  };
  return <RestartWaitContext.Provider value={wait}>{children}</RestartWaitContext.Provider>;
}

function useSecondsSince(since: number): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), MS_PER_SECOND);
    return () => window.clearInterval(timer);
  }, []);
  return Math.max(0, Math.floor((now - since) / MS_PER_SECOND));
}

function Waiting({ since, className }: { since: number; className?: string }) {
  const seconds = useSecondsSince(since);
  return (
    <div role="status" className={cn("flex items-center gap-3", className)}>
      <span
        aria-hidden
        className="size-5 shrink-0 rotate-45 rounded-full border-2 border-input border-t-foreground will-change-transform contain-layout contain-paint motion-safe:animate-spin"
      />
      <div className="flex min-w-0 flex-col">
        <span className="font-medium">Saved. Restarting cider…</span>
        <span className="text-small text-muted-on-fill">Reconnecting · {seconds} s</span>
      </div>
    </div>
  );
}

/**
 * The restart wait, while one runs: a bar at the top of the page from `lg`, and
 * below it a bar over the tab bar at the foot of the screen.
 */
export function RestartBanner() {
  const { since } = useRestartWait("RestartBanner");
  const layout = useLayout();
  if (since === null) {
    return null;
  }
  if (layout === "desktop") {
    return (
      <Waiting
        since={since}
        className="min-h-14 rounded-xl border border-input bg-secondary py-2 pr-2 pl-4 text-body"
      />
    );
  }
  // Outside the page, so it covers the tab bar it replaces.
  return createPortal(
    <Waiting
      since={since}
      className="fixed inset-x-0 bottom-0 z-50 border-t border-border bg-sidebar pt-3 pr-[calc(16px+var(--inset-right))] pb-[max(12px,var(--inset-bottom))] pl-[calc(16px+var(--inset-left))] text-body"
    />,
    document.body,
  );
}

/** The forms a restart locks: dimmed and inert while cider restarts after a save. */
export function RestartLock({ children, className }: { children: ReactNode; className?: string }) {
  const restarting = useRestarting();
  return (
    <div inert={restarting} className={cn(className, restarting && "opacity-50")}>
      {children}
    </div>
  );
}
