/**
 * RevealRow. The one-time-secret-reveal SHAPE
 * the API-key dialog uses.
 * This is the OPPOSITE of `SecretField`: the secret is shown exactly once on
 * issue and never read back. This component pins the invariants every caller reuses
 * rather than re-inventing — a read-only revealed value, an explicit "shown
 * once" warning, an `aria-label`, and copy-to-clipboard with a manual-copy
 * fallback when the Clipboard API is unavailable or rejects.
 *
 * It is intentionally backend-agnostic: it renders a value the caller already
 * holds.
 */
import { Check, Copy, TriangleAlert } from "lucide-react";

import { Button } from "@/components/ui/button";
import { useCopy } from "@/hooks/useCopy";
import { cn } from "@/lib/utils";

export interface RevealRowProps {
  /** The secret to reveal exactly once. */
  value: string;
  /** Accessible label for the revealed value (e.g. "API key"). */
  label: string;
  /** Warning copy; defaults to the canonical "shown once" message. */
  warning?: string;
  className?: string;
}

export function RevealRow({
  value,
  label,
  warning = "Copy this secret now — it is shown once and cannot be retrieved again.",
  className,
}: RevealRowProps) {
  const { copied, failed, copy } = useCopy(value);

  return (
    <div className={cn("flex flex-col gap-3", className)}>
      <div className="flex items-start gap-2.5 rounded-md bg-status-missing/10 px-3.5 py-2.5">
        <TriangleAlert className="mt-0.5 size-4 shrink-0 text-status-missing" aria-hidden />
        <p className="text-sm text-foreground">{warning}</p>
      </div>
      <div className="flex items-center gap-2 rounded-md border border-border bg-background px-3.5 py-2.5">
        <output
          aria-label={label}
          className="min-w-0 flex-1 truncate font-mono text-sm select-all"
          title={value}
        >
          {value}
        </output>
        <Button
          type="button"
          variant="outline"
          size="sm"
          // copy never rejects; a failed one shows the manual-copy prompt.
          onClick={() => void copy()}
        >
          {copied ? (
            <Check className="size-3.5" aria-hidden />
          ) : (
            <Copy className="size-3.5" aria-hidden />
          )}
          {copied ? "Copied" : "Copy"}
        </Button>
      </div>
      {failed ? (
        <p className="text-xs text-muted-foreground">
          Clipboard unavailable — select the value above and copy it manually.
        </p>
      ) : null}
    </div>
  );
}
