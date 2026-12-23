import { useId, useState, type ReactNode } from "react";
import { Link } from "react-router";
import { ChevronDown, Disc3, Film, Tv, type LucideIcon } from "lucide-react";

import { formatBytes, formatCount } from "@/lib/format";
import { TONE_TEXT } from "@/lib/status/chip";
import { tmdbImage } from "@/lib/tmdbImage";
import {
  phoneLines,
  rowChip,
  rowKey,
  rowLine,
  rowLink,
  rowReason,
  rowTitle,
  type UpcomingRow as Row,
} from "@/lib/upcoming";
import { cn, unreachable } from "@/lib/utils";
import { useOpenParts } from "@/hooks/useOpenParts";
import { PHONE_ICON_BUTTON } from "@/components/primitives/phone-search";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";

const ART_BOX = { poster: "h-[48px] w-[32px]", cover: "size-[32px]" } as const;

interface Art {
  readonly src: string | null | undefined;
  readonly shape: "poster" | "cover";
  readonly icon: LucideIcon;
}

function artOf(row: Row): Art {
  switch (row.kind) {
    case "episode":
      return { src: row.item.series.poster_url, shape: "poster", icon: Tv };
    case "drop":
      return { src: row.episodes[0].series.poster_url, shape: "poster", icon: Tv };
    case "movie":
      return { src: row.item.movie.poster_url, shape: "poster", icon: Film };
    case "album":
      return { src: row.item.cover_art_url, shape: "cover", icon: Disc3 };
    default:
      return unreachable(row, `unknown row: ${String(row)}`);
  }
}

function RowArt({ row }: { row: Row }) {
  const [failed, setFailed] = useState(false);
  const { src, shape, icon: Icon } = artOf(row);
  const box = ART_BOX[shape];
  if (src && !failed) {
    return (
      <img
        src={tmdbImage(src, "w92")}
        alt=""
        loading="lazy"
        onError={() => setFailed(true)}
        className={cn("shrink-0 rounded-sm bg-secondary object-cover", box)}
      />
    );
  }
  return (
    <span
      aria-hidden
      className={cn(
        "grid shrink-0 place-items-center rounded-sm bg-secondary text-muted-on-fill",
        box,
      )}
    >
      <Icon className="size-[16px]" />
    </span>
  );
}

function DropEpisodes({ row, id }: { row: Extract<Row, { kind: "drop" }>; id: string }) {
  return (
    <ul id={id} className="border-t border-border">
      {row.episodes.map((item) => {
        const episode: Row = { kind: "episode", item };
        const chip = rowChip(episode, { progress: null });
        return (
          <li key={item.episode.id}>
            <Link
              to={rowLink(episode)}
              className="flex min-h-11 flex-wrap items-center gap-x-3 gap-y-1 py-2 pr-4 pl-16 text-small focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
            >
              <span className="min-w-0 flex-1">{rowLine(episode)}</span>
              {chip === null ? null : <StatusChip status={chip} variant="line" />}
            </Link>
          </li>
        );
      })}
    </ul>
  );
}

function useDrop(row: Row) {
  const { isOpen, setOpen } = useOpenParts();
  const id = useId();
  if (row.kind !== "drop") {
    return null;
  }
  const part = rowKey(row);
  const open = isOpen(part);
  return {
    open,
    id,
    handleToggle: () => setOpen(part, !open),
    count: formatCount(row.episodes.length),
    list: open ? <DropEpisodes row={row} id={id} /> : null,
  };
}

const LINK_FOCUS =
  "focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset";

interface UpcomingRowProps {
  readonly row: Row;
  readonly progress: number | null;
  readonly action?: ReactNode;
}

/**
 * A phone row: its body one link (artwork, title, what comes out, and a state worth
 * telling as a line with a missing row's short reason or a drop's network after it),
 * and `action` or a drop's expander a 44 px sibling. `progress` (0–1) is its download's.
 */
export function UpcomingPhoneRow({ row, progress, action }: UpcomingRowProps) {
  const drop = useDrop(row);
  const chip = rowChip(row, { progress });
  const { line, afterState } = phoneLines(row);
  return (
    <li>
      <div className="flex items-center pr-1">
        <Link
          to={rowLink(row)}
          className={cn(
            "flex min-h-19 min-w-0 flex-1 items-center gap-3 py-2 pr-3 pl-4",
            LINK_FOCUS,
          )}
        >
          <RowArt row={row} />
          <span className="min-w-0 flex-1">
            <span className="line-clamp-2 text-body-m font-medium wrap-break-word">
              {rowTitle(row)}
            </span>
            <span className="block text-small wrap-break-word text-muted-foreground">{line}</span>
            {chip === null ? null : (
              <span className="block text-small">
                <StatusChip status={chip} variant="inline" />
                {afterState ? (
                  <span className="text-muted-foreground">{` · ${afterState}`}</span>
                ) : null}
              </span>
            )}
          </span>
        </Link>
        {drop ? (
          <button
            type="button"
            aria-expanded={drop.open}
            aria-controls={drop.id}
            aria-label={`${drop.count} episodes`}
            onClick={drop.handleToggle}
            className={cn(PHONE_ICON_BUTTON, "size-[44px] text-muted-foreground")}
          >
            <ChevronDown
              className={cn("size-[20px] transition-transform", drop.open && "rotate-180")}
            />
          </button>
        ) : (
          action
        )}
      </div>
      {drop?.list}
    </li>
  );
}

function DesktopAction({ row, action }: { row: Row; action?: ReactNode }) {
  if (action) {
    return action;
  }
  if (row.kind === "episode" && row.item.episode.state === "available") {
    const size = row.item.episode.size_bytes;
    return size ? (
      <span className="font-mono text-small text-muted-foreground">{formatBytes(size)}</span>
    ) : null;
  }
  return null;
}

/**
 * A desktop row: artwork and title (one link), the chip of a state worth telling, then
 * `action`, a drop's expander, or an arrived episode's size. `progress` (0–1) is its
 * download's.
 */
export function UpcomingDesktopRow({ row, progress, action }: UpcomingRowProps) {
  const drop = useDrop(row);
  const chip = rowChip(row, { progress });
  const reason = rowReason(row);
  return (
    <li>
      <div
        className={cn(
          "grid min-h-16 items-center gap-4 px-4 py-2",
          chip === null
            ? "grid-cols-[32px_minmax(0,1fr)_120px]"
            : "grid-cols-[32px_minmax(0,1fr)_128px_120px]",
        )}
      >
        <Link
          to={rowLink(row)}
          className={cn("col-span-2 grid grid-cols-subgrid items-center rounded-sm", LINK_FOCUS)}
        >
          <RowArt row={row} />
          <span className="min-w-0">
            <span className="block truncate text-body font-medium">{rowTitle(row)}</span>
            <span className="block text-small text-muted-foreground">
              {rowLine(row)}
              {reason ? (
                <>
                  {" · "}
                  <span data-visual-part="status" className={TONE_TEXT.missing}>
                    {reason}
                  </span>
                </>
              ) : null}
            </span>
          </span>
        </Link>
        {chip === null ? null : (
          <span className="flex">
            <StatusChip status={chip} />
          </span>
        )}
        <span className="flex justify-end">
          {drop ? (
            <Button
              variant="ghost"
              size="sm"
              aria-expanded={drop.open}
              aria-controls={drop.id}
              onClick={drop.handleToggle}
              className="h-8 px-2 text-small text-muted-foreground"
            >
              {drop.count} episodes
              <ChevronDown
                className={cn("size-4 transition-transform", drop.open && "rotate-180")}
                aria-hidden
              />
            </Button>
          ) : (
            <DesktopAction row={row} {...(action === undefined ? {} : { action })} />
          )}
        </span>
      </div>
      {drop?.list}
    </li>
  );
}
