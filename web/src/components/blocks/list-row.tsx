import { Fragment, type ReactNode } from "react";
import { Link } from "react-router";
import type { LucideIcon } from "lucide-react";

import type { ChipStatus } from "@/lib/status/chip";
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

/**
 * A part of a row's small line. A text or a status is never cut, `more` the words that go on
 * after a status; `cut` marks the words that give way when the line is too long, `end` what
 * closes them and stays.
 */
export type LinePart =
  | string
  | ChipStatus
  | { readonly status: ChipStatus; readonly more: string }
  | { readonly cut: string; readonly end?: string };

interface ListRowProps {
  to: string;
  thumb: Thumb;
  title: string;
  line: readonly (LinePart | null)[];
  status?: ChipStatus;
  action?: RowAction;
  error?: ReactNode;
}

// In px, so a thumb keeps its size and its column when the text grows.
const THUMB_SIZE = {
  poster: { row: "h-[60px] w-[40px]", cell: "h-[48px] w-[32px]" },
  cover: { row: "size-[40px]", cell: "size-[40px]" },
  round: { row: "size-[40px]", cell: "size-[40px]" },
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

function saysSomething(part: LinePart | null): part is LinePart {
  return part !== null && (typeof part === "string" || !("cut" in part) || part.cut !== "");
}

function LinePartText({ part }: { part: LinePart }) {
  if (typeof part === "string") {
    return <span className="shrink-0">{part}</span>;
  }
  if ("tone" in part) {
    return <StatusChip status={part} variant="word" className="shrink-0" />;
  }
  if ("status" in part) {
    return (
      <span className="shrink-0">
        <StatusChip status={part.status} variant="word" />
        {` ${part.more}`}
      </span>
    );
  }
  return (
    <>
      <span className="min-w-0 truncate @max-[20rem]:whitespace-normal">{part.cut}</span>
      {part.end === undefined ? null : <span className="shrink-0">{` ${part.end}`}</span>}
    </>
  );
}

/**
 * The small line under a row's title, its parts joined with dots, on the phone and in a
 * table cell; `null` and empty words are left out, and with no part left it draws nothing.
 */
export function RowLine({ parts }: { parts: readonly (LinePart | null)[] }) {
  const said = parts.filter(saysSomething);
  return said.length === 0 ? null : (
    // The spaces around a dot stand at the edge of a flex item, where they would collapse. In a
    // row too narrow for one line (`ListRow`) the parts run on as text.
    <span className="flex min-w-0 text-small whitespace-pre text-muted-foreground @max-[20rem]:block @max-[20rem]:whitespace-normal">
      {said.map((part, i) => (
        <Fragment key={i}>
          {i === 0 ? null : <span className="shrink-0"> · </span>}
          <LinePartText part={part} />
        </Fragment>
      ))}
    </span>
  );
}

/**
 * The phone list row: 64 px, 73 px with a poster, its body one link (thumb, the title with the
 * status chip on its line, the small line under both) and its action a sibling button, never
 * inside the link. Narrower than 20 rem, as enlarged text makes it, the title takes up to two
 * lines and the chip stands under the small line.
 */
export function ListRow({ to, thumb, title, line, status, action, error }: ListRowProps) {
  const poster = thumb.shape === "poster";
  // The row's 1 px bottom border makes it 64 px, or 73 px with a poster.
  const height = poster ? "min-h-18" : "min-h-15.75 py-2";
  // A music row leaves room for the A–Z strip; a poster list has none.
  const edge = action ? "pr-1" : poster ? "pr-4" : "pr-8";
  return (
    <li className="@container border-b border-border">
      <div className={cn("flex min-h-15.75 items-center", edge)}>
        <Link
          to={to}
          className={cn(
            "grid min-w-0 flex-1 grid-cols-[40px_1fr] items-center gap-3 pl-4 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset",
            height,
          )}
        >
          <RowThumb thumb={thumb} />
          <span className="min-w-0 @max-[20rem]:flex @max-[20rem]:flex-col @max-[20rem]:py-2">
            <span className="flex items-center gap-3 @max-[20rem]:contents">
              <span className="min-w-0 flex-1 truncate text-body-m font-medium @max-[20rem]:line-clamp-2 @max-[20rem]:flex-none @max-[20rem]:whitespace-normal">
                {title}
              </span>
              {status ? (
                <StatusChip
                  status={status}
                  className="shrink-0 @max-[20rem]:order-last @max-[20rem]:mt-1 @max-[20rem]:h-auto @max-[20rem]:min-h-6 @max-[20rem]:max-w-full @max-[20rem]:self-start @max-[20rem]:py-0.5 @max-[20rem]:whitespace-normal"
                />
              ) : null}
            </span>
            <RowLine parts={line} />
          </span>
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
