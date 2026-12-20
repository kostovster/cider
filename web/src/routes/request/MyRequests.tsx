import { useState } from "react";
import { Link } from "react-router";
import { toast } from "sonner";

import { isOpenRequest, useCancelRequest, useMyRequests } from "@/hooks/useRequestPortal";
import { RequestApiError, type RequestView } from "@/lib/requestApi";
import { requestLine } from "@/lib/status";
import { seasonsName } from "@/lib/seasons";
import { Heading } from "@/components/primitives/heading";
import { ErrorState } from "@/components/primitives/error-state";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { DownloadBar, Poster } from "@/components/request/PosterFrame";
import { KIND_LABEL, type PortalKind } from "@/lib/portalKind";
import { cn } from "@/lib/utils";

function kindOf(request: RequestView): PortalKind {
  return request.kind === "series" ? "series" : "movie";
}

function metaOf(request: RequestView): string {
  return [
    KIND_LABEL[kindOf(request)],
    ...(request.year != null ? [String(request.year)] : []),
    ...(request.season_partial.length > 0 ? [seasonsName(request.season_partial)] : []),
  ].join(" · ");
}

function completedAt(request: RequestView): number {
  return request.progress?.kind === "available" ? Date.parse(request.progress.since) : 0;
}

function RequestStatus({ request, nowMs }: { request: RequestView; nowMs: number }) {
  const cancel = useCancelRequest();
  const [failure, setFailure] = useState<string | null>(null);
  const line = requestLine({ audience: "requester", request }, nowMs);
  const progress = request.progress?.kind === "downloading" ? request.progress.progress : null;

  const handleCancel = () => {
    setFailure(null);
    cancel.mutate(request.id, {
      onSuccess: () => toast.success(`Cancelled “${request.title}”`),
      onError: (err: unknown) =>
        setFailure(err instanceof RequestApiError ? err.message : "The cancel did not go through."),
    });
  };

  return (
    <div className="col-start-2 mt-1.25 flex min-w-0 flex-col gap-2 lg:col-start-3 lg:row-start-1 lg:mt-0">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-x-3 gap-y-1">
        {line ? <StatusChip variant="line" status={line.status} className="text-small" /> : null}
        {request.status === "pending" ? (
          <Button
            variant="outline"
            className="h-11 lg:h-8"
            onClick={handleCancel}
            disabled={cancel.isPending}
          >
            {cancel.isPending ? "Cancelling…" : "Cancel"}
          </Button>
        ) : null}
      </div>
      {progress !== null ? <DownloadBar progress={progress} className="lg:w-60" /> : null}
      {request.status === "declined" && request.decline_reason ? (
        <p className="text-small text-muted-foreground">{request.decline_reason}</p>
      ) : null}
      {failure ? (
        <p role="alert" className="text-small text-status-failed">
          {failure}
        </p>
      ) : null}
    </div>
  );
}

function RequestRow({ request, nowMs }: { request: RequestView; nowMs: number }) {
  return (
    <li className="grid grid-cols-[48px_minmax(0,1fr)] grid-rows-[auto_1fr] items-start gap-x-3 px-4 py-3 lg:min-h-21 lg:grid-cols-[40px_minmax(0,1fr)_360px] lg:grid-rows-1 lg:items-center lg:gap-x-3">
      <Poster
        posterUrl={request.poster_url}
        kind={kindOf(request)}
        className="row-span-2 w-12 lg:row-span-1 lg:w-10"
      />
      <div className="min-w-0">
        <div className="truncate text-body-m font-medium lg:text-body">{request.title}</div>
        <div className="text-small text-muted-foreground">{metaOf(request)}</div>
      </div>
      <RequestStatus request={request} nowMs={nowMs} />
    </li>
  );
}

function Group({
  title,
  requests,
  nowMs,
  first,
}: {
  title: string;
  requests: readonly RequestView[];
  nowMs: number;
  first?: boolean;
}) {
  if (requests.length === 0) {
    return null;
  }
  return (
    <section aria-label={title} className={cn("mt-6", !first && "lg:mt-8")}>
      <div className="mb-2 flex min-h-6 items-center lg:mb-3 lg:min-h-9">
        <Heading
          level={2}
          className="text-small font-semibold text-muted-foreground lg:text-subsection lg:text-foreground"
        >
          {title}
        </Heading>
      </div>
      <ul className="divide-y divide-border rounded-lg border border-border bg-card shadow-card">
        {requests.map((request) => (
          <RequestRow key={request.id} request={request} nowMs={nowMs} />
        ))}
      </ul>
    </section>
  );
}

function RequestGroups({ all }: { all: readonly RequestView[] }) {
  const nowMs = Date.now();
  const open = all.filter(isOpenRequest).sort((a, b) => b.created_at - a.created_at);
  const done = all
    .filter((r) => r.status === "completed")
    .sort((a, b) => completedAt(b) - completedAt(a));
  const declined = all.filter((r) => r.status === "declined");
  return (
    <>
      <p className="text-body-m text-muted-foreground lg:mt-1">
        {open.length > 0 ? `${open.length} on the way` : "Nothing on the way"}
      </p>
      <Group title="On the way" requests={open} nowMs={nowMs} first />
      <Group title="In library" requests={done} nowMs={nowMs} first={open.length === 0} />
      <Group
        title="Declined"
        requests={declined}
        nowMs={nowMs}
        first={open.length === 0 && done.length === 0}
      />
    </>
  );
}

function RequestsBody() {
  const requests = useMyRequests();
  if (requests.isLoading) {
    return (
      <div className="mt-6 flex flex-col gap-3" aria-busy="true">
        <Skeleton className="h-21 w-full" />
        <Skeleton className="h-21 w-full" />
      </div>
    );
  }
  if (requests.error) {
    return (
      <ErrorState
        className="mt-6"
        title="Could not load your requests"
        message="cider did not answer. Try again in a moment."
        onRetry={() => void requests.refetch()}
      />
    );
  }
  const all = requests.data ?? [];
  if (all.length === 0) {
    return (
      <p className="mt-2 text-body-m text-muted-foreground">
        Nothing requested yet.{" "}
        <Link
          to="/request/browse"
          className="relative text-link underline-offset-4 after:absolute after:inset-x-0 after:-inset-y-3 hover:underline"
        >
          Browse titles
        </Link>
      </p>
    );
  }
  return <RequestGroups all={all} />;
}

/** The requester's own requests: those on the way, those in the library, those declined. */
export function MyRequests() {
  return (
    <div className="mx-auto w-full max-w-3xl lg:max-w-220">
      <div className="mt-1 flex min-h-13 items-center lg:mt-0 lg:min-h-0">
        <Heading level={1}>My requests</Heading>
      </div>
      <RequestsBody />
    </div>
  );
}
