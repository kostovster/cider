import { useState, type ReactNode } from "react";
import { Link } from "react-router";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { Search } from "lucide-react";

import { api, type AdminRequestView } from "@/lib/api";
import { dotJoin, formatAgo, wholePercent } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { seasonsName } from "@/lib/seasons";
import type { RequestCondition, RequestLine } from "@/lib/status";
import { titlePath } from "@/lib/titlePath";
import { cn, unreachable } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import { Artwork } from "@/components/primitives/artwork";
import { kindThumb } from "@/components/primitives/kind-thumb";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Textarea } from "@/components/ui/textarea";

const PHONE_ACTION = "h-11 w-full px-4 py-0 text-body-m font-medium";
const POSTER_SIZE = "w92";
const SEARCHED_REQUEST_LISTS = [
  queryKeys.adminRequests("approved"),
  queryKeys.adminRequests("completed"),
];

export type RequestStatus = "pending" | "approved" | "completed" | "declined";

function libraryPath(request: AdminRequestView): string | null {
  return request.library_id == null ? null : titlePath(request.kind, request.library_id);
}

function seasonsAsked(request: AdminRequestView): string | null {
  if (request.kind !== "series") {
    return null;
  }
  return request.season_partial.length === 0
    ? "All seasons, plus new ones"
    : seasonsName(request.season_partial);
}

function Thumb({ request }: { request: AdminRequestView }) {
  return (
    <Artwork
      thumb={kindThumb(request.kind === "series" ? "series" : "movie", request.poster_url ?? null)}
      size={POSTER_SIZE}
      lazy={false}
      className="h-15 w-10 shrink-0 rounded-sm bg-secondary"
      glyphClassName="size-4"
    />
  );
}

function Title({ request, layout }: { request: AdminRequestView; layout: Layout }) {
  const to = libraryPath(request);
  const className = cn(
    "block truncate font-medium",
    layout === "desktop" ? "text-body" : "text-body-m",
  );
  if (to === null) {
    return (
      <p className={className} title={request.title}>
        {request.title}
      </p>
    );
  }
  return (
    <Link
      to={to}
      title={request.title}
      className={cn(
        className,
        "rounded-sm hover:underline focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
        layout === "phone" && "-my-2.5 py-2.5",
      )}
    >
      {request.title}
    </Link>
  );
}

function Meta({
  request,
  requester,
  asked,
  layout,
}: {
  request: AdminRequestView;
  requester: string;
  asked: boolean;
  layout: Layout;
}) {
  const line = dotJoin([
    request.kind === "series" ? "Series" : "Movie",
    layout === "desktop" && request.year != null ? String(request.year) : null,
    requester,
    asked ? formatAgo(request.created_at) : null,
  ]);
  return <p className="truncate text-small text-muted-foreground">{line}</p>;
}

function doneFraction(progress: AdminRequestView["progress"]): number | null {
  if (progress == null) {
    return null;
  }
  switch (progress.kind) {
    case "downloading":
      return progress.progress;
    case "seasons":
      return progress.complete / progress.requested;
    case "waiting_for_release":
    case "in_cinemas":
    case "waiting_to_air":
    case "searching":
    case "available":
      return null;
    default:
      return unreachable(progress, `Unhandled request progress: ${JSON.stringify(progress)}`);
  }
}

// Only a line reporting a download draws a bar: a series with no season complete reads Searching.
const BARRED: ReadonlySet<RequestCondition> = new Set(["downloading", "seasons"]);

function ProgressBar({
  request,
  line,
  layout,
}: {
  request: AdminRequestView;
  line: RequestLine;
  layout: Layout;
}) {
  const fraction = BARRED.has(line.condition) ? doneFraction(request.progress) : null;
  if (fraction === null) {
    return null;
  }
  const percent = wholePercent(fraction);
  return (
    <div
      role="progressbar"
      aria-label={`${request.title} progress`}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent}
      className={cn(
        "h-1 overflow-hidden rounded-full bg-progress-track",
        layout === "desktop" ? "w-50" : "w-full",
      )}
    >
      <div
        className="h-full rounded-full bg-status-downloading-dot"
        style={{ width: `${percent}%` }}
      />
    </div>
  );
}

function Status({
  request,
  line,
  layout,
}: {
  request: AdminRequestView;
  line: RequestLine | null;
  layout: Layout;
}) {
  if (line === null) {
    return null;
  }
  return (
    <div className="flex min-w-0 flex-col gap-2">
      <StatusChip variant="line" status={line.status} className="text-small" />
      <ProgressBar request={request} line={line} layout={layout} />
    </div>
  );
}

interface RowParts {
  readonly request: AdminRequestView;
  readonly meta: ReactNode;
  readonly says: ReactNode;
  readonly actions?: ReactNode;
  readonly error?: ReactNode;
}

function DesktopRow({ request, meta, says, actions, error }: RowParts) {
  return (
    <li className="grid min-h-21 grid-cols-[40px_minmax(0,1fr)_240px_168px] items-center gap-4 border-t border-border px-4 py-3 first:border-t-0 xl:grid-cols-[40px_minmax(0,1fr)_340px_200px]">
      <Thumb request={request} />
      <div className="min-w-0">
        <Title request={request} layout="desktop" />
        {meta}
        {error}
      </div>
      <div className="min-w-0">{says}</div>
      <div className="flex items-center justify-end gap-2">{actions}</div>
    </li>
  );
}

function PhoneRow({ request, meta, says, actions, error }: RowParts) {
  return (
    <li className="grid grid-cols-[40px_minmax(0,1fr)] gap-3 border-t border-border px-4 py-3 first:border-t-0">
      <Thumb request={request} />
      <div className="min-w-0">
        <Title request={request} layout="phone" />
        {meta}
        {says ? <div className="mt-1">{says}</div> : null}
        {error}
      </div>
      {actions ? (
        <div className="col-span-2 grid auto-cols-fr grid-flow-col gap-2">{actions}</div>
      ) : null}
    </li>
  );
}

function Row({ layout, ...parts }: RowParts & { layout: Layout }) {
  return layout === "desktop" ? <DesktopRow {...parts} /> : <PhoneRow {...parts} />;
}

function useInvalidate() {
  const queryClient = useQueryClient();
  return (...statuses: RequestStatus[]) => {
    for (const status of statuses) {
      // invalidateQueries never rejects; a failed refetch shows in its section.
      void queryClient.invalidateQueries({ queryKey: queryKeys.adminRequests(status) });
    }
  };
}

function useDecline(request: AdminRequestView, onDeclined: () => void) {
  const invalidate = useInvalidate();
  return useMutation({
    mutationFn: (reason: string) => {
      const trimmed = reason.trim();
      return api.declineRequest(request.id, { reason: trimmed === "" ? null : trimmed });
    },
    onSuccess: () => {
      toast.success(`Declined ${request.title}`);
      invalidate("pending", "declined");
      onDeclined();
    },
  });
}

function DeclineDialog({ request, layout }: { request: AdminRequestView; layout: Layout }) {
  const [open, setOpen] = useState(false);
  const [reason, setReason] = useState("");
  const decline = useDecline(request, () => {
    setOpen(false);
    setReason("");
  });
  const onOpenChange = (next: boolean) => {
    // A decline in flight holds its dialog open, so its refusal lands there.
    if (!next && decline.isPending) {
      return;
    }
    setOpen(next);
    if (!next) {
      decline.reset();
    }
  };
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <Button
        variant="outline"
        className={layout === "desktop" ? DESKTOP_ROW_ACTION : PHONE_ACTION}
        onClick={() => setOpen(true)}
        aria-label={`Decline ${request.title}`}
      >
        Decline
      </Button>
      <DialogContent showCloseButton={!decline.isPending}>
        <DeclineConfirm
          title={request.title}
          reason={reason}
          onReason={setReason}
          pending={decline.isPending}
          error={decline.isError ? decline.error : null}
          onCancel={() => onOpenChange(false)}
          onDecline={() => decline.mutate(reason)}
        />
      </DialogContent>
    </Dialog>
  );
}

interface DeclineConfirmProps {
  readonly title: string;
  readonly reason: string;
  readonly onReason: (reason: string) => void;
  readonly pending: boolean;
  readonly error: unknown;
  readonly onCancel: () => void;
  readonly onDecline: () => void;
}

function DeclineConfirm({
  title,
  reason,
  onReason,
  pending,
  error,
  onCancel,
  onDecline,
}: DeclineConfirmProps) {
  return (
    <>
      <DialogHeader>
        <DialogTitle>Decline {title}?</DialogTitle>
        <DialogDescription>
          Optionally tell the requester why. The reason is recorded on the request.
        </DialogDescription>
      </DialogHeader>
      <Textarea
        value={reason}
        onChange={(e) => onReason(e.target.value)}
        placeholder="Reason (optional)"
        aria-label="Decline reason"
      />
      {error === null ? null : <RowError error={error} fallback="Couldn't decline." />}
      <DialogFooter>
        <Button variant="outline" onClick={onCancel} disabled={pending}>
          Cancel
        </Button>
        <Button variant="destructive" onClick={onDecline} disabled={pending}>
          {pending ? "Declining…" : "Decline"}
        </Button>
      </DialogFooter>
    </>
  );
}

function useApprove(request: AdminRequestView) {
  const invalidate = useInvalidate();
  return useMutation({
    mutationFn: () => api.approveRequest(request.id),
    onSuccess: () => {
      toast.success(`Approved ${request.title}`);
      invalidate("pending", "approved", "completed");
    },
  });
}

/** A request waiting for the operator: what it asks for, Decline and Approve. */
export function WaitingRow({
  request,
  requester,
  layout,
}: {
  request: AdminRequestView;
  requester: string;
  layout: Layout;
}) {
  const approve = useApprove(request);
  const asked = seasonsAsked(request);
  return (
    <Row
      request={request}
      layout={layout}
      meta={<Meta request={request} requester={requester} asked layout={layout} />}
      says={asked === null ? null : <p className="text-small">{asked}</p>}
      error={
        approve.isError ? <RowError error={approve.error} fallback="Couldn't approve." /> : null
      }
      actions={
        <>
          <DeclineDialog request={request} layout={layout} />
          <Button
            // The drawn primary button keeps the outline one's 1 px border, in no colour.
            className={cn(
              layout === "desktop" ? DESKTOP_ROW_ACTION : PHONE_ACTION,
              "border border-transparent",
            )}
            onClick={() => approve.mutate()}
            disabled={approve.isPending}
            aria-label={`Approve ${request.title}`}
          >
            {approve.isPending ? "Approving…" : "Approve"}
          </Button>
        </>
      }
    />
  );
}

function SearchButton({
  request,
  movieId,
  layout,
  onError,
}: {
  request: AdminRequestView;
  movieId: number;
  layout: Layout;
  onError: (error: unknown) => void;
}) {
  const search = useSearchMissing(
    { kind: "movie", id: movieId },
    { subject: request.title, alsoInvalidates: SEARCHED_REQUEST_LISTS },
  );
  const handleClick = () => {
    onError(null);
    search.mutate(undefined, { onError });
  };
  const desktop = layout === "desktop";
  return (
    <Button
      variant="outline"
      className={desktop ? DESKTOP_ROW_ACTION : PHONE_ACTION}
      onClick={handleClick}
      disabled={search.isPending}
      aria-label={`Search for ${request.title}`}
    >
      <Search className={desktop ? "size-4" : "size-5"} aria-hidden />
      {search.isPending ? "Searching…" : desktop ? "Search" : "Search again"}
    </Button>
  );
}

/** An approved request: its state word, and Search when its last search found nothing. */
export function ApprovedRow({
  request,
  line,
  requester,
  layout,
}: {
  request: AdminRequestView;
  line: RequestLine | null;
  requester: string;
  layout: Layout;
}) {
  const [error, setError] = useState<unknown>(null);
  const movieId = request.kind === "movie" ? request.library_id : null;
  const search =
    line?.condition === "search_failed" && movieId != null ? (
      <SearchButton request={request} movieId={movieId} layout={layout} onError={setError} />
    ) : null;
  const approvedAge =
    layout === "desktop" && request.decided_at != null ? (
      <span className="text-small text-muted-foreground">
        Approved {formatAgo(request.decided_at).toLowerCase()}
      </span>
    ) : null;
  return (
    <Row
      request={request}
      layout={layout}
      meta={<Meta request={request} requester={requester} asked={false} layout={layout} />}
      says={<Status request={request} line={line} layout={layout} />}
      error={error === null ? null : <RowError error={error} fallback={SEARCH_FAILED} />}
      actions={search ?? approvedAge}
    />
  );
}

/** A completed request and when it became available. */
export function CompletedRow({
  request,
  line,
  requester,
  layout,
}: {
  request: AdminRequestView;
  line: RequestLine | null;
  requester: string;
  layout: Layout;
}) {
  const says =
    layout === "phone" && line !== null ? (
      // Drawn as an inline status in a 14/20 block line, which sits 1 px lower than a flex one.
      <div className="text-body">
        <StatusChip variant="line" status={line.status} className="text-small" />
      </div>
    ) : (
      <Status request={request} line={line} layout={layout} />
    );
  return (
    <Row
      request={request}
      layout={layout}
      meta={<Meta request={request} requester={requester} asked={false} layout={layout} />}
      says={says}
    />
  );
}

/** A declined request, when it was declined and the reason given. */
export function DeclinedRow({
  request,
  requester,
  layout,
}: {
  request: AdminRequestView;
  requester: string;
  layout: Layout;
}) {
  const when =
    request.decided_at == null
      ? "Declined"
      : `Declined ${formatAgo(request.decided_at).toLowerCase()}`;
  return (
    <Row
      request={request}
      layout={layout}
      meta={<Meta request={request} requester={requester} asked={false} layout={layout} />}
      says={
        <p className="text-small break-words text-muted-foreground">
          {request.decline_reason ? `${when}: ${request.decline_reason}` : when}
        </p>
      }
    />
  );
}
