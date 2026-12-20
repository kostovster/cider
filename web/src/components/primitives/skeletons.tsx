/**
 * Content-shaped skeletons. Each occupies the same
 * layout its resolved content will, to avoid layout shift: a table and a
 * settings form. They wrap `ui/skeleton` (cd-shimmer),
 * whose sweep already collapses to a static block under `prefers-reduced-motion`.
 */
import { Skeleton } from "@/components/ui/skeleton";
import { cn } from "@/lib/utils";

export interface TableSkeletonProps {
  rows?: number;
  columns?: number;
  dense?: boolean;
  className?: string | undefined;
}

export function TableSkeleton({
  rows = 8,
  columns = 4,
  dense = false,
  className,
}: TableSkeletonProps) {
  return (
    <div
      data-testid="table-skeleton"
      aria-hidden
      className={cn("overflow-hidden rounded-lg border border-border", className)}
    >
      {Array.from({ length: rows }, (_, r) => (
        <div
          key={r}
          className={cn(
            "flex items-center gap-4 border-b border-border last:border-b-0",
            dense ? "px-3 py-2" : "px-4 py-3",
          )}
        >
          {Array.from({ length: columns }, (_, c) => (
            <Skeleton key={c} className={cn("h-4", c === 0 ? "flex-[2]" : "flex-1")} />
          ))}
        </div>
      ))}
    </div>
  );
}

export function FormSkeleton({ fields = 4, className }: { fields?: number; className?: string }) {
  return (
    <div data-testid="form-skeleton" aria-hidden className={cn("flex flex-col gap-5", className)}>
      {Array.from({ length: fields }, (_, i) => (
        <div key={i} className="flex flex-col gap-2">
          <Skeleton className="h-3.5 w-24" />
          <Skeleton className="h-9 w-full" />
        </div>
      ))}
    </div>
  );
}
