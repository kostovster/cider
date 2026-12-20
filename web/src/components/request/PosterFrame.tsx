import { Link } from "react-router";

import { Artwork } from "@/components/primitives/artwork";
import { kindThumb } from "@/components/primitives/kind-thumb";
import { StatusChip } from "@/components/primitives/status-chip";
import type { ChipStatus } from "@/lib/status";
import { wholePercent } from "@/lib/format";
import { KIND_LABEL, type PortalKind } from "@/lib/portalKind";
import { cn } from "@/lib/utils";

/** A download's progress as a 4 px bar, drawn over a poster or under a status line. */
export function DownloadBar({ progress, className }: { progress: number; className?: string }) {
  const percent = wholePercent(progress);
  return (
    <span
      role="progressbar"
      aria-label="Download progress"
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent}
      className={cn("block h-1 overflow-hidden rounded-full bg-progress-track", className)}
    >
      <span
        className="block h-full rounded-full bg-status-downloading-dot transition-[width]"
        style={{ width: `${percent}%` }}
      />
    </span>
  );
}

/** A title's poster through the artwork proxy, or its kind's glyph on a neutral tile. */
export function Poster({
  posterUrl,
  kind,
  className,
}: {
  posterUrl: string | null | undefined;
  kind: PortalKind;
  className?: string;
}) {
  return (
    <span
      className={cn("relative block aspect-[2/3] shrink-0 overflow-hidden rounded-md", className)}
    >
      <Artwork
        thumb={kindThumb(kind, posterUrl ?? null)}
        size="w342"
        lazy
        className="absolute inset-0 h-full w-full bg-secondary"
        glyphClassName="size-6"
      />
    </span>
  );
}

/**
 * A Browse grid card: the poster (with a progress bar while it downloads), the
 * title, and one line under it: the title's state (`phoneStatus` in its place
 * below `lg` when given), or its kind when it can be requested. With `to`, the
 * whole card opens the title page.
 */
export function PosterFrame({
  title,
  kind,
  posterUrl,
  status,
  phoneStatus,
  downloadProgress,
  to,
  from,
}: {
  title: string;
  kind: PortalKind;
  posterUrl: string | null | undefined;
  status: ChipStatus | null;
  phoneStatus?: ChipStatus | null;
  downloadProgress: number | null | undefined;
  to: string | undefined;
  /** The page the title page's Back link returns to. */
  from?: string;
}) {
  const body = (
    <>
      <span className="relative block">
        <Poster posterUrl={posterUrl} kind={kind} className="w-full" />
        {downloadProgress != null ? (
          <DownloadBar
            progress={downloadProgress}
            className="absolute inset-x-2 bottom-2 bg-background"
          />
        ) : null}
      </span>
      <span className="mt-2 block truncate text-small font-medium lg:text-body" title={title}>
        {title}
      </span>
      {status ? (
        <>
          <StatusChip
            variant="line"
            status={status}
            className={cn("mt-0.5 flex min-h-4.5 text-caption", phoneStatus && "max-lg:hidden")}
          />
          {phoneStatus ? (
            <StatusChip
              variant="line"
              status={phoneStatus}
              className="mt-0.5 flex min-h-4.5 text-caption lg:hidden"
            />
          ) : null}
        </>
      ) : (
        <span className="mt-0.5 block text-caption text-muted-foreground">{KIND_LABEL[kind]}</span>
      )}
    </>
  );
  if (to === undefined) {
    return <div className="min-w-0">{body}</div>;
  }
  return (
    <Link
      to={to}
      state={from === undefined ? undefined : { from }}
      className="block min-w-0 rounded-md focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:ring-offset-background focus-visible:outline-none"
    >
      {body}
    </Link>
  );
}
