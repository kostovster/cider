import type { ReactNode } from "react";
import { Lock } from "lucide-react";

import { StatusReason } from "@/components/primitives/status-chip";
import { errorMessage } from "@/lib/api";
import { connectionChip, type ConnectionCheck } from "@/lib/status";
import { cn } from "@/lib/utils";
import { checkReason } from "@/routes/admin/settings/connection-check";

/** The reason a failed check gives, under the row it belongs to. */
export function CheckReason({
  check,
  kind,
  className,
}: {
  check: ConnectionCheck;
  kind: "server" | "source";
  className?: string;
}) {
  const reason = checkReason(check);
  if (reason === undefined) {
    return null;
  }
  return (
    <StatusReason status={connectionChip(check, kind)} {...(className ? { className } : {})}>
      {reason}
    </StatusReason>
  );
}

/** A connection's settings that failed to load, with Retry. */
export function LoadFailed({
  error,
  fallback,
  onRetry,
}: {
  error: unknown;
  fallback: string;
  onRetry: () => void;
}) {
  return (
    <p role="alert" className="px-4 py-3 text-small text-status-failed">
      {errorMessage(error, fallback)}{" "}
      <button
        type="button"
        className="min-h-11 min-w-11 underline lg:min-h-0 lg:min-w-0"
        onClick={onRetry}
      >
        Retry
      </button>
    </p>
  );
}

/** "Saved" for a stored secret, which is never sent back. */
export function SavedPill() {
  return (
    <span className="inline-flex h-6 items-center gap-1.5 rounded-md bg-secondary px-2 text-caption font-medium text-muted-on-fill">
      <Lock aria-hidden className="size-3.5" />
      Saved
    </span>
  );
}

interface KvRowProps {
  label: string;
  htmlFor?: string;
  children: ReactNode;
  action?: ReactNode;
  stacked?: boolean;
  className?: string;
}

/**
 * A settings row naming one value: the label in a 200 px column from `lg`, the
 * value, then an optional `action`. Below `lg` the value sits at the row's end;
 * a `stacked` row, for a field too wide to share the line, puts it under the
 * label below `xl`.
 */
export function KvRow({
  label,
  htmlFor,
  children,
  action,
  stacked = false,
  className,
}: KvRowProps) {
  // The row's key, drawn apart from a form's field label: muted from `lg`.
  const name =
    htmlFor === undefined ? (
      <span className="lg:text-muted-foreground">{label}</span>
    ) : (
      <label htmlFor={htmlFor} className="lg:text-muted-foreground">
        {label}
      </label>
    );
  return (
    <div className="@container">
      <div
        className={cn(
          "flex min-h-14 gap-x-4 gap-y-2 px-4 py-2.5 text-body-m lg:py-3 lg:text-body",
          stacked
            ? "flex-col max-lg:py-3 xl:grid xl:grid-cols-[200px_minmax(0,1fr)_auto] xl:items-center"
            : "items-center justify-between lg:grid lg:grid-cols-[200px_minmax(0,1fr)_auto] lg:items-center @max-[14rem]:flex-wrap",
          className,
        )}
      >
        {name}
        <div
          className={cn(
            "flex min-w-0 items-center gap-2",
            !stacked && "justify-end text-muted-foreground lg:justify-start lg:text-foreground",
          )}
        >
          {children}
        </div>
        {action === undefined ? (
          <span aria-hidden className={stacked ? "max-xl:hidden" : "max-lg:hidden"} />
        ) : (
          action
        )}
      </div>
    </div>
  );
}
