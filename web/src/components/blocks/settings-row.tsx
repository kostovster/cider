import type { ReactNode } from "react";
import { Link } from "react-router";
import { ChevronRight, type LucideIcon } from "lucide-react";

import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { StatusChip } from "@/components/primitives/status-chip";
import { TONE_TEXT, type ChipStatus, type ReasonTone } from "@/lib/status/chip";
import { cn } from "@/lib/utils";

/**
 * The card settings rows sit in, one rule between rows, drawn at the top of the lower row;
 * a form's save bar inside it stays in view as it does outside one.
 */
export const SETTINGS_CARD = cn(
  "[&>*+*]:border-t [&>*+*]:border-border",
  CARD_SURFACE,
  // A clip, not the surface's hidden overflow: a hidden one makes the card the
  // scroll box a sticky save bar inside it sticks to.
  "overflow-clip",
);

/**
 * A row's 36 px icon tile, 32 px below `lg`; a failing row's tile is red. A row too narrow for
 * its words with enlarged text leaves it out.
 */
export function RowTile({ icon: Icon, failing = false }: { icon: LucideIcon; failing?: boolean }) {
  return (
    <span
      aria-hidden
      className={cn(
        "grid size-[32px] shrink-0 place-items-center rounded-md lg:size-[36px] @max-[9rem]:hidden",
        failing ? "bg-status-failed-soft text-status-failed" : "bg-secondary text-foreground",
      )}
    >
      <Icon className="size-[18px]" />
    </span>
  );
}

interface SettingsRowProps {
  leading: ReactNode;
  title: string;
  /** Sets the title in the mono face, for a path. */
  mono?: boolean;
  /** A word or tag after the title, before its chip: a profile's library, Default. */
  tag?: ReactNode;
  chip?: ChipStatus;
  /** A chip at the row's end, beside the chevron of a `to` row. */
  trailingChip?: ChipStatus;
  /** Why a broken thing is broken, in red above the line. */
  reason?: ReactNode;
  /** `off` sets the reason in the muted colour, for one that is no failure. */
  reasonTone?: ReasonTone;
  detail: ReactNode;
  /** Wraps a long line instead of cutting it short. */
  wrapDetail?: boolean;
  to?: string;
  /** Makes the tile, the name and the line one button, as `to` makes them a link. */
  onOpen?: () => void;
  /** An `onOpen` row that opens in place: its state, and the chevron turned down while open. */
  expanded?: boolean;
  actions?: ReactNode;
  error?: ReactNode;
  option?: boolean;
  className?: string;
}

const PAD = "py-2.5 pl-4 lg:py-3";
const END = "pr-3 lg:pr-4";
const OPTION_END = "pr-4";
const NARROW_WRAP = "@max-[20rem]:wrap-break-word @max-[20rem]:whitespace-normal";

/**
 * A settings row: the leading tile, the name with its tag and chip, the line with
 * the one number or reason, then the row's controls. With `to` (or `onOpen`) the
 * tile, the name and the line are one link (or button), and the controls sit beside
 * it, never inside it. An `option` row is one setting, as the option rows are drawn:
 * below `lg` its title is regular weight and its controls end 16 px from the card's edge.
 */
export function SettingsRow({
  leading,
  title,
  mono = false,
  tag,
  chip,
  trailingChip,
  reason,
  reasonTone = "failed",
  detail,
  wrapDetail = false,
  to,
  onOpen,
  expanded,
  actions,
  error,
  option = false,
  className,
}: SettingsRowProps) {
  const end = option ? OPTION_END : END;
  const chevron = (
    <ChevronRight
      aria-hidden
      className={cn(
        "size-5 shrink-0 text-muted-foreground transition-transform motion-reduce:transition-none lg:size-6",
        expanded === true && "rotate-90",
      )}
    />
  );
  const opens = to !== undefined || onOpen !== undefined;
  const body = (
    <>
      {leading}
      <span className="block min-w-0 flex-1">
        <span className="flex min-w-0 items-center gap-2 @max-[20rem]:flex-wrap @max-[20rem]:gap-y-1">
          <span
            className={cn(
              "truncate text-body-m lg:text-body lg:font-medium",
              NARROW_WRAP,
              !option && "font-medium",
              mono && "font-mono max-lg:text-[0.9375rem]/6",
            )}
          >
            {title}
          </span>
          {tag === undefined ? null : (
            <>
              {" "}
              <span className="shrink-0 text-body-m text-muted-foreground lg:text-body">{tag}</span>
            </>
          )}
          {chip ? <StatusChip status={chip} /> : null}
        </span>{" "}
        {reason ? (
          <>
            <span className={cn("mt-0.5 block text-small wrap-break-word", TONE_TEXT[reasonTone])}>
              {reason}
            </span>{" "}
          </>
        ) : null}
        <span
          className={cn(
            "block text-small text-muted-foreground",
            wrapDetail ? "" : cn("truncate", NARROW_WRAP),
          )}
        >
          {detail}
        </span>
      </span>
    </>
  );
  const opener = cn(
    "flex min-w-0 flex-1 items-center gap-3 self-stretch text-left outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
    PAD,
    actions ? "" : end,
  );
  const openerEnd = actions ? null : trailingChip ? (
    <span className="flex shrink-0 items-center gap-1">
      <StatusChip status={trailingChip} />
      {chevron}
    </span>
  ) : (
    chevron
  );
  return (
    <div data-slot="settings-row" className="@container">
      <div className={cn("flex min-h-16 items-center gap-2", className)}>
        {to !== undefined ? (
          <Link to={to} className={opener}>
            {body}
            {openerEnd}
          </Link>
        ) : onOpen !== undefined ? (
          <button type="button" aria-expanded={expanded} onClick={onOpen} className={opener}>
            {body}
            {openerEnd}
          </button>
        ) : (
          <div className={cn("flex min-w-0 flex-1 items-center gap-3", PAD, actions ? "" : end)}>
            {body}
          </div>
        )}
        {actions ? (
          <div className={cn("flex shrink-0 items-center gap-2", end)}>
            {actions}
            {opens ? chevron : null}
          </div>
        ) : null}
      </div>
      {error ? (
        <div className="-mt-1.5 pr-4 pb-2.5 pl-[calc(1.75rem+32px)] lg:pl-[calc(1.75rem+36px)]">
          {error}
        </div>
      ) : null}
    </div>
  );
}
