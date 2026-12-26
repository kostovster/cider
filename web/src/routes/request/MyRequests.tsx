import { useState } from "react";
import { Link } from "react-router";
import { ChevronRight } from "lucide-react";
import { toast } from "sonner";

import { useAskAgain, useCancelRequest, useMyRequests } from "@/hooks/useRequestPortal";
import { useRequestedNotice } from "@/hooks/useRequestedNotice";
import { PORTAL_HOME } from "@/lib/pages";
import { cancelFailure, isConflict, requestFailure, type RequestView } from "@/lib/requestApi";
import { requestPlace, type RequestPlace } from "@/lib/requestPlace";
import { requestLine } from "@/lib/status/requests";
import { portalTitlePath } from "@/lib/titlePath";
import { seasonsName } from "@/lib/seasons";
import { Heading } from "@/components/primitives/heading";
import { ErrorState } from "@/components/primitives/error-state";
import { PageTitle } from "@/components/primitives/page-title";
import { WRAPPING_ACTION } from "@/components/primitives/row-action";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { DownloadBar, Poster } from "@/components/request/PosterFrame";
import { KIND_LABEL, type PortalKind } from "@/lib/portalKind";
import { cn, unreachable } from "@/lib/utils";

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

function titlePage(request: RequestView): string {
  const kind = kindOf(request);
  return portalTitlePath(kind, Number(kind === "series" ? request.tvdb_id : request.tmdb_id));
}

const ROW_BUTTON = cn(WRAPPING_ACTION, "relative z-10 lg:h-8 lg:max-w-none");

interface RowActionProps {
  request: RequestView;
  onFailure: (message: string | null) => void;
}

function CancelButton({ request, onFailure }: RowActionProps) {
  const cancel = useCancelRequest();
  // The re-read takes the row away before the cancel ends, and its toast must still show.
  const handleCancel = async () => {
    onFailure(null);
    try {
      await cancel.mutateAsync(request.id);
      toast.success(`Cancelled “${request.title}”`);
    } catch (err) {
      onFailure(cancelFailure(err));
    }
  };
  return (
    <Button
      variant="outline"
      className={ROW_BUTTON}
      // Fire-and-forget is safe: handleCancel reports every failure.
      onClick={() => void handleCancel()}
      disabled={cancel.isPending}
    >
      {cancel.isPending ? "Cancelling…" : "Cancel"}
    </Button>
  );
}

function AskAgainButton({ request, onFailure }: RowActionProps) {
  const ask = useAskAgain();
  const notify = useRequestedNotice();
  // The new request takes this row's place in the list before the ask ends.
  const handleAskAgain = async () => {
    onFailure(null);
    try {
      notify(await ask.mutateAsync(request));
    } catch (err) {
      // A refusal says the title is not open to a request any more, which the row then shows.
      if (!isConflict(err)) {
        onFailure(requestFailure(err));
      }
    }
  };
  return (
    <Button
      variant="outline"
      className={ROW_BUTTON}
      // Fire-and-forget is safe: handleAskAgain reports every failure but a refusal, which the row shows.
      onClick={() => void handleAskAgain()}
      disabled={ask.isPending}
    >
      {ask.isPending ? "Asking…" : "Ask again"}
    </Button>
  );
}

function RowAction({ request, onFailure }: RowActionProps) {
  switch (request.action) {
    case "cancel":
      return <CancelButton request={request} onFailure={onFailure} />;
    case "ask_again":
      return <AskAgainButton request={request} onFailure={onFailure} />;
    case null:
      return <ChevronRight className="size-5 text-muted-foreground" aria-hidden />;
    default:
      return unreachable(request.action, `Unhandled request action: ${String(request.action)}`);
  }
}

function RequestStatus({
  request,
  failure,
  nowMs,
}: {
  request: RequestView;
  failure: string | null;
  nowMs: number;
}) {
  const line = requestLine({ audience: "requester", request }, nowMs);
  const detail = request.status === "declined" ? request.decline_reason : line?.detail;
  return (
    <div className="mt-1.25 flex min-w-0 flex-col items-start gap-0.5 lg:mt-0">
      {line === null ? null : line.condition === "gone" ? (
        <StatusChip variant="word" status={line.status} className="text-small font-normal" />
      ) : (
        <StatusChip
          variant="line"
          status={line.status}
          className="text-body-m lg:text-body @max-[20rem]:max-w-full @max-[20rem]:wrap-anywhere"
        />
      )}
      {detail ? <p className="text-small text-muted-foreground">{detail}</p> : null}
      {line?.download == null ? null : (
        <DownloadBar progress={line.download} className="mt-1.5 w-full lg:w-60" />
      )}
      {failure ? (
        <p role="alert" className="text-small text-status-failed">
          {failure}
        </p>
      ) : null}
    </div>
  );
}

function RequestRow({ request, nowMs }: { request: RequestView; nowMs: number }) {
  const [failure, setFailure] = useState<string | null>(null);
  return (
    <li className="relative grid grid-cols-[48px_minmax(0,1fr)_auto] items-center gap-x-3 px-4 py-3 first:rounded-t-lg last:rounded-b-lg has-[a:focus-visible]:ring-2 has-[a:focus-visible]:ring-ring has-[a:focus-visible]:ring-inset lg:min-h-21 lg:grid-cols-[40px_minmax(0,1fr)_auto] @max-[20rem]:grid-cols-[48px_minmax(0,1fr)]">
      <Poster
        posterUrl={request.poster_url}
        kind={kindOf(request)}
        className="w-[48px] self-start lg:w-[40px] lg:self-center"
      />
      <div className="grid min-w-0 lg:grid-cols-[minmax(0,1fr)_360px] lg:items-center lg:gap-x-3">
        <div className="min-w-0">
          <Link
            to={titlePage(request)}
            className="block truncate text-body-m font-medium outline-none after:absolute after:inset-0 lg:text-body"
          >
            {request.title}
          </Link>
          <div className="text-small text-muted-foreground">{metaOf(request)}</div>
        </div>
        <RequestStatus request={request} failure={failure} nowMs={nowMs} />
      </div>
      <div className="flex justify-end lg:w-24 @max-[20rem]:col-start-2 @max-[20rem]:mt-2">
        <RowAction request={request} onFailure={setFailure} />
      </div>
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
  first: boolean;
}) {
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
      <ul className="@container divide-y divide-border rounded-lg border border-border bg-card shadow-card">
        {requests.map((request) => (
          <RequestRow key={request.id} request={request} nowMs={nowMs} />
        ))}
      </ul>
    </section>
  );
}

const GROUPS = [
  { place: "on_the_way", title: "On the way" },
  { place: "in_library", title: "In library" },
  { place: "earlier", title: "Earlier" },
  { place: "declined", title: "Declined" },
] as const satisfies readonly { place: RequestPlace; title: string }[];

function RequestGroups({ all }: { all: readonly RequestView[] }) {
  const nowMs = Date.now();
  const groups = GROUPS.map(({ place, title }) => ({
    title,
    requests: all.filter((request) => requestPlace(request) === place),
  })).filter((group) => group.requests.length > 0);
  return (
    <>
      {all.some((request) => requestPlace(request) === "on_the_way") ? null : (
        <p className="text-body-m text-muted-foreground lg:mt-1">Nothing on the way</p>
      )}
      {groups.map((group, i) => (
        <Group key={group.title} {...group} nowMs={nowMs} first={i === 0} />
      ))}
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
          to={PORTAL_HOME}
          className="relative text-link underline-offset-4 after:absolute after:inset-x-0 after:-inset-y-3 hover:underline"
        >
          Browse titles
        </Link>
      </p>
    );
  }
  return <RequestGroups all={all} />;
}

/** The requester's own requests: on the way, in the library, there earlier, declined. */
export function MyRequests() {
  return (
    <div className="mx-auto w-full max-w-3xl lg:max-w-220">
      <div className="mt-1 flex min-h-13 items-center lg:mt-0 lg:min-h-0">
        <PageTitle>My requests</PageTitle>
      </div>
      <RequestsBody />
    </div>
  );
}
