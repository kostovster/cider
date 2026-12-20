/**
 * ErrorState. Every error surface gets a retry path: `onRetry` is REQUIRED, rendered
 * as an outline Retry button (never the filled primary — retry is recovery, not
 * a CTA).
 */
import { AlertTriangle } from "lucide-react";

import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";

export interface ErrorStateProps {
  title?: React.ReactNode;
  message: React.ReactNode;
  onRetry: () => void;
  retryLabel?: string;
  className?: string;
}

export function ErrorState({
  title = "Something went wrong",
  message,
  onRetry,
  retryLabel = "Retry",
  className,
}: ErrorStateProps) {
  return (
    <div
      role="alert"
      className={cn(
        "flex flex-col items-center gap-4 rounded-lg border border-status-failed-soft bg-card px-7 py-[38px] text-center",
        className,
      )}
    >
      <div className="flex size-11 items-center justify-center rounded-md bg-status-failed/15 text-status-failed">
        <AlertTriangle className="size-[22px]" aria-hidden />
      </div>
      <div className="flex max-w-[34ch] flex-col gap-1.5">
        <p className="text-body font-semibold">{title}</p>
        <p className="text-[13px] text-muted-foreground">{message}</p>
      </div>
      <Button variant="outline" className="text-[13px] max-lg:h-11 max-lg:px-4" onClick={onRetry}>
        {retryLabel}
      </Button>
    </div>
  );
}
