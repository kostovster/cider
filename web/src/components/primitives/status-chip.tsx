import type { ReactNode } from "react";
import { cva, type VariantProps } from "class-variance-authority";

import { TONE_TEXT, type ChipStatus, type StatusTone } from "@/lib/status/chip";
import { cn } from "@/lib/utils";

const TONE_DOT: Readonly<Record<StatusTone, string>> = {
  available: "bg-status-available-dot",
  missing: "bg-status-missing-dot",
  failed: "bg-status-failed-dot",
  downloading: "bg-status-downloading-dot",
  upcoming: "bg-status-upcoming-dot",
  off: "border-[1.5px] border-muted-foreground",
};

const statusChip = cva("min-w-0 font-medium", {
  variants: {
    variant: {
      chip: "inline-flex h-6 items-center gap-1.5 rounded-full border border-border px-2 text-caption whitespace-nowrap",
      line: "inline-flex items-center gap-1.5",
      // Inline, dot and all, so a truncating parent's one ellipsis can end the word
      // too; a flex status is clipped mid-glyph instead.
      inline: "inline",
      word: "inline-flex items-center gap-1.5",
    },
  },
});

type Variant = NonNullable<VariantProps<typeof statusChip>["variant"]>;

// The drawn chip's hollow ring is an 8 px dot plus its 1.5 px border, 11 px
// across; a drawn status line's ring is 8 px across, its border inside.
const statusDot = cva("size-2 shrink-0 rounded-full", {
  variants: {
    variant: { chip: "", line: "", inline: "mr-1.5 inline-block align-middle" },
    off: { true: "", false: "" },
  },
  compoundVariants: [{ variant: "chip", off: true, class: "size-2.75" }],
});

interface StatusChipProps {
  status: ChipStatus;
  variant?: Variant;
  className?: string;
}

/**
 * A status as a dot and its word: the bordered `chip` pill, a status `line`, an
 * `inline` line a truncating parent can end in an ellipsis, or the coloured `word`
 * alone; `off` draws a hollow dot.
 */
export function StatusChip({ status, variant = "chip", className }: StatusChipProps) {
  return (
    <span
      data-visual-part="status"
      className={cn(statusChip({ variant }), TONE_TEXT[status.tone], className)}
    >
      {variant === "word" ? null : (
        <span
          aria-hidden
          className={cn(statusDot({ variant, off: status.tone === "off" }), TONE_DOT[status.tone])}
        />
      )}
      {status.word}
    </span>
  );
}

/** The line under a status naming why it holds, in the status's tone. */
export function StatusReason({
  status,
  children,
  className,
}: {
  status: ChipStatus;
  children: ReactNode;
  className?: string;
}) {
  return (
    <p
      data-visual-part="status"
      className={cn("text-small break-words", TONE_TEXT[status.tone], className)}
    >
      {children}
    </p>
  );
}
