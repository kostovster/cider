import type { ReactNode } from "react";
import { Link } from "react-router";
import type { LucideIcon } from "lucide-react";

import type { ChipStatus } from "@/lib/status";
import { cn } from "@/lib/utils";
import { Artwork, type Thumb } from "@/components/primitives/artwork";
import { PHONE_ICON_BUTTON } from "@/components/primitives/phone-search";
import { StatusChip } from "@/components/primitives/status-chip";

interface RowAction {
  readonly label: string;
  readonly icon: LucideIcon;
  readonly onSelect: () => void;
  readonly busy: boolean;
}

interface ListRowProps {
  to: string;
  thumb: Thumb;
  title: string;
  meta: ReactNode;
  status?: ChipStatus;
  action?: RowAction;
  error?: ReactNode;
}

const THUMB_SIZE = {
  poster: { row: "h-15 w-10", cell: "h-12 w-8" },
  cover: { row: "size-10", cell: "size-10" },
  round: { row: "size-10", cell: "size-10" },
} as const;

/** A row's thumb: 40 px, a poster 40×60 in a list row and 32×48 in a desktop table cell. */
export function RowThumb({ thumb, place = "row" }: { thumb: Thumb; place?: "row" | "cell" }) {
  return (
    <Artwork
      thumb={thumb}
      size="w185"
      lazy
      className={cn(
        "shrink-0 bg-secondary text-body font-semibold text-muted-on-fill",
        THUMB_SIZE[thumb.shape][place],
        thumb.shape === "round" ? "rounded-full" : "rounded-sm",
      )}
      glyphClassName="size-4"
    />
  );
}

/**
 * The phone list row: 64 px, 73 px with a poster, its body one link (thumb, title, a line under it, the
 * status chip) and its action a sibling button, never inside the link.
 */
export function ListRow({ to, thumb, title, meta, status, action, error }: ListRowProps) {
  const poster = thumb.shape === "poster";
  // The row's 1 px bottom border makes it 64 px, or 73 px with a poster.
  const height = poster ? "min-h-18" : "min-h-15.75 py-2";
  // A music row leaves room for the A–Z strip; a poster list has none.
  const edge = action ? "pr-1" : poster ? "pr-4" : "pr-8";
  return (
    <li className="border-b border-border">
      <div className={cn("flex min-h-15.75 items-center", edge)}>
        <Link
          to={to}
          className={cn(
            "grid min-w-0 flex-1 grid-cols-[40px_1fr_auto] items-center gap-3 pl-4 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset",
            height,
          )}
        >
          <RowThumb thumb={thumb} />
          <span className="min-w-0">
            <span className="block truncate text-body-m font-medium">{title}</span>
            <span className="block truncate text-small text-muted-foreground">{meta}</span>
          </span>
          {status ? <StatusChip status={status} /> : null}
        </Link>
        {action ? (
          <button
            type="button"
            aria-label={`${action.label}: ${title}`}
            aria-busy={action.busy}
            disabled={action.busy}
            onClick={action.onSelect}
            className={cn(PHONE_ICON_BUTTON, "disabled:opacity-50")}
          >
            <action.icon className="size-5.5" aria-hidden />
          </button>
        ) : null}
      </div>
      {error ? <div className="-mt-2 pr-4 pb-2 pl-17">{error}</div> : null}
    </li>
  );
}
