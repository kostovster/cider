/**
 * EmptyState. Icon + title + description + optional
 * action. The caller picks the variant: `first-run` (dashed border, brand-soft
 * icon tile, a CTA to add the first item) vs `zero-results` (calm neutral, no
 * implied error — "nothing matches these filters").
 */
import type { LucideIcon } from "lucide-react";

import { cn } from "@/lib/utils";

export type EmptyVariant = "first-run" | "zero-results";

export interface EmptyStateProps {
  icon: LucideIcon;
  title: React.ReactNode;
  description?: React.ReactNode;
  action?: React.ReactNode;
  variant?: EmptyVariant;
  className?: string;
}

export function EmptyState({
  icon: Icon,
  title,
  description,
  action,
  variant = "zero-results",
  className,
}: EmptyStateProps) {
  const firstRun = variant === "first-run";
  return (
    <div
      className={cn(
        "flex flex-col items-center gap-4 rounded-lg bg-card px-7 py-[38px] text-center",
        firstRun ? "border border-dashed border-input" : "border border-border",
        className,
      )}
    >
      <div
        className={cn(
          "flex size-11 items-center justify-center rounded-md",
          firstRun ? "bg-primary/15 text-link" : "bg-muted text-muted-foreground",
        )}
      >
        <Icon className="size-[22px]" aria-hidden />
      </div>
      <div className="flex max-w-[32ch] flex-col gap-1.5">
        <p className="text-body font-semibold wrap-anywhere">{title}</p>
        {description ? <p className="text-[13px] text-muted-foreground">{description}</p> : null}
      </div>
      {action ? <div className="mt-1 w-full">{action}</div> : null}
    </div>
  );
}
