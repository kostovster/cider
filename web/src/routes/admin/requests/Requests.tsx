import type { ReactNode } from "react";
import { Link } from "react-router";
import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { UsersRound } from "lucide-react";

import { api, type AdminRequestView, type UserView } from "@/lib/api";
import { formatCount } from "@/lib/format";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { requestLine, type RequestCondition, type RequestLine } from "@/lib/status/requests";
import { cn } from "@/lib/utils";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useOpenParts } from "@/hooks/useOpenParts";
import { REQUESTS_POLL_MS } from "@/hooks/useRequestPortal";
import { HEADER_ACTION } from "@/components/blocks/detail-header";
import { QueryBand } from "@/components/blocks/query-band";
import { CardRow } from "@/components/primitives/card-row";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { ContentContainer } from "@/components/primitives/content-container";
import { PageHeader } from "@/components/primitives/page-header";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import {
  ApprovedRow,
  CompletedRow,
  DeclinedRow,
  WaitingRow,
  type RequestStatus,
} from "@/routes/admin/requests/request-row";
import { PORTAL_HOME } from "@/routes/request/redirect";

const PARTS = { completed: "completed", declined: "declined" } as const;
const COMPLETED_SHOWN: Record<Layout, number> = { desktop: 4, phone: 2 };
const MORE_TEXT: Record<Layout, { card: string; line: string }> = {
  desktop: { card: "min-h-11 text-body", line: "text-small" },
  phone: { card: "min-h-14 text-body-m", line: "text-body" },
};

// Who needs the operator first: a search that found nothing, a title gone from
// the library, then what is moving, then what waits on a date.
const APPROVED_ORDER: readonly RequestCondition[] = [
  "search_failed",
  "not_in_library",
  "searching",
  "downloading",
  "partly_ready",
  "waiting_to_air",
  "in_cinemas",
  "waiting_for_release",
  "release_undated",
  "not_released",
  "available",
];

interface Lined {
  readonly request: AdminRequestView;
  readonly line: RequestLine | null;
}

function rank(line: RequestLine | null): number {
  return line === null ? APPROVED_ORDER.length : APPROVED_ORDER.indexOf(line.condition);
}

function approvedInOrder(requests: readonly AdminRequestView[], nowMs: number): Lined[] {
  return requests
    .map((request) => ({ request, line: requestLine({ audience: "operator", request }, nowMs) }))
    .sort(
      (a, b) =>
        rank(a.line) - rank(b.line) || (a.request.decided_at ?? 0) - (b.request.decided_at ?? 0),
    );
}

function latestFirst(requests: readonly AdminRequestView[]): AdminRequestView[] {
  return [...requests].sort((a, b) => (b.decided_at ?? 0) - (a.decided_at ?? 0));
}

function completedInOrder(requests: readonly AdminRequestView[]): AdminRequestView[] {
  const isGone = (request: AdminRequestView) => request.progress?.kind === "gone";
  const latest = latestFirst(requests);
  return [...latest.filter((request) => !isGone(request)), ...latest.filter(isGone)];
}

function newestFirst(requests: readonly AdminRequestView[]): AdminRequestView[] {
  return [...requests].sort((a, b) => b.created_at - a.created_at);
}

function requesterNames(users: readonly UserView[] | undefined): (id: number) => string {
  const names = new Map<number, string>();
  for (const user of users ?? []) {
    const at = user.username.indexOf("@");
    names.set(user.id, at > 0 ? user.username.slice(0, at) : user.username);
  }
  return (id) => names.get(id) ?? `User ${id}`;
}

function useRequestList(
  status: RequestStatus,
  refetchInterval: number | false = false,
): UseQueryResult<AdminRequestView[]> {
  return useQuery({
    queryKey: queryKeys.adminRequests(status),
    queryFn: ({ signal }) => api.listRequests(status, signal),
    refetchInterval,
  });
}

function Section({
  title,
  count,
  layout,
  children,
}: {
  title: string;
  count: number | null;
  layout: Layout;
  children: ReactNode;
}) {
  return (
    <section aria-label={title}>
      {layout === "desktop" ? (
        <div className="mt-8 mb-3 flex items-baseline gap-2">
          <h2 className="text-subsection font-semibold">{title}</h2>
          {count === null ? null : (
            <span className="text-body font-medium text-muted-foreground">
              {formatCount(count)}
            </span>
          )}
        </div>
      ) : (
        <h2 className="mt-6 mb-2 flex min-h-6 items-center text-small font-semibold text-muted-foreground">
          {count === null ? title : `${title} · ${formatCount(count)}`}
        </h2>
      )}
      {children}
    </section>
  );
}

function band(what: string) {
  return {
    loading: <Skeleton className="h-40 w-full" />,
    title: `Couldn't load ${what}`,
    fallbackMessage: `Failed to load ${what}.`,
  };
}

function count(query: UseQueryResult<AdminRequestView[]>): number | null {
  return query.data ? query.data.length : null;
}

function MoreLink({
  label,
  layout,
  inCard,
  onClick,
}: {
  label: string;
  layout: Layout;
  inCard: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        "inline-flex items-center font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
        // Out of a card the 44 px target overhangs its 20 px text line, as drawn.
        inCard
          ? "w-full border-t border-border px-4 focus-visible:ring-inset"
          : "-my-[12px] min-h-[44px]",
        MORE_TEXT[layout][inCard ? "card" : "line"],
      )}
    >
      {label}
    </button>
  );
}

interface ListProps {
  readonly nameOf: (id: number) => string;
  readonly layout: Layout;
}

function Waiting({
  pending,
  nameOf,
  layout,
}: ListProps & { pending: UseQueryResult<AdminRequestView[]> }) {
  if (pending.isSuccess && pending.data.length === 0) {
    return null;
  }
  return (
    <Section title="Waiting for approval" count={count(pending)} layout={layout}>
      <QueryBand query={pending} {...band("the requests waiting for approval")}>
        {(requests) => (
          <ul className={CARD_SURFACE}>
            {newestFirst(requests).map((request) => (
              <WaitingRow
                key={request.id}
                request={request}
                requester={nameOf(request.requester_id)}
                layout={layout}
              />
            ))}
          </ul>
        )}
      </QueryBand>
    </Section>
  );
}

function Approved({
  approved,
  nameOf,
  layout,
  nowMs,
}: ListProps & { approved: UseQueryResult<AdminRequestView[]>; nowMs: number }) {
  if (approved.isSuccess && approved.data.length === 0) {
    return null;
  }
  return (
    <Section title="On the way" count={count(approved)} layout={layout}>
      <QueryBand query={approved} {...band("the approved requests")}>
        {(requests) => (
          <ul className={CARD_SURFACE}>
            {approvedInOrder(requests, nowMs).map(({ request, line }) => (
              <ApprovedRow
                key={request.id}
                request={request}
                line={line}
                requester={nameOf(request.requester_id)}
                layout={layout}
              />
            ))}
          </ul>
        )}
      </QueryBand>
    </Section>
  );
}

function CompletedList({
  requests,
  nameOf,
  layout,
  nowMs,
}: ListProps & { requests: readonly AdminRequestView[]; nowMs: number }) {
  const { isOpen, setOpen } = useOpenParts();
  const ordered = completedInOrder(requests);
  const shown = isOpen(PARTS.completed) ? ordered : ordered.slice(0, COMPLETED_SHOWN[layout]);
  return (
    <div className={CARD_SURFACE}>
      <ul>
        {shown.map((request) => (
          <CompletedRow
            key={request.id}
            request={request}
            line={requestLine({ audience: "operator", request }, nowMs)}
            requester={nameOf(request.requester_id)}
            layout={layout}
          />
        ))}
      </ul>
      {shown.length < ordered.length ? (
        <MoreLink
          label={`Show all ${formatCount(ordered.length)}`}
          layout={layout}
          inCard
          onClick={() => setOpen(PARTS.completed, true)}
        />
      ) : null}
    </div>
  );
}

function Completed({
  completed,
  nameOf,
  layout,
  nowMs,
}: ListProps & { completed: UseQueryResult<AdminRequestView[]>; nowMs: number }) {
  if (completed.isSuccess && completed.data.length === 0) {
    return null;
  }
  return (
    <Section title="Completed" count={count(completed)} layout={layout}>
      <QueryBand query={completed} {...band("the completed requests")}>
        {(requests) => (
          <CompletedList requests={requests} nameOf={nameOf} layout={layout} nowMs={nowMs} />
        )}
      </QueryBand>
    </Section>
  );
}

function DeclinedList({
  declined,
  nameOf,
  layout,
}: ListProps & { declined: UseQueryResult<AdminRequestView[]> }) {
  return (
    <Section title="Declined" count={count(declined)} layout={layout}>
      <QueryBand query={declined} {...band("the declined requests")}>
        {(requests) => (
          <ul className={CARD_SURFACE}>
            {latestFirst(requests).map((request) => (
              <DeclinedRow
                key={request.id}
                request={request}
                requester={nameOf(request.requester_id)}
                layout={layout}
              />
            ))}
          </ul>
        )}
      </QueryBand>
    </Section>
  );
}

function Declined({
  declined,
  nameOf,
  layout,
  othersFailed,
}: ListProps & { declined: UseQueryResult<AdminRequestView[]>; othersFailed: boolean }) {
  const { isOpen, setOpen } = useOpenParts();
  if (declined.isError || isOpen(PARTS.declined)) {
    return <DeclinedList declined={declined} nameOf={nameOf} layout={layout} />;
  }
  // A page with a failed list leads with its Retry, not a link to the declined.
  if (declined.data === undefined || declined.data.length === 0 || othersFailed) {
    return null;
  }
  return (
    <p className="mt-4 flex">
      <MoreLink
        label={`${formatCount(declined.data.length)} declined`}
        layout={layout}
        inCard={false}
        onClick={() => setOpen(PARTS.declined, true)}
      />
    </p>
  );
}

const BROWSE_AND_REQUEST = "Browse and request";

function BrowseButton() {
  return (
    <Button asChild variant="outline" className={HEADER_ACTION}>
      <Link to={PORTAL_HOME}>
        <UsersRound aria-hidden />
        {BROWSE_AND_REQUEST}
      </Link>
    </Button>
  );
}

export function Requests() {
  const layout = useLayout();
  const nowMs = Date.now();
  const pending = useRequestList("pending");
  // A finished request leaves Approved for Completed, so both are asked again.
  const approved = useRequestList("approved", REQUESTS_POLL_MS);
  const completed = useRequestList("completed", REQUESTS_POLL_MS);
  const declined = useRequestList("declined");
  const users = useQuery(queries.users());
  const nameOf = requesterNames(users.data);
  // What waits or is on the way stands below under its own heading and count.
  const quiet = pending.data?.length === 0 && approved.data?.length === 0;

  return (
    <ContentContainer>
      <PageHeader
        title="Requests"
        description={quiet ? "Nothing waiting for you" : undefined}
        actions={layout === "desktop" ? <BrowseButton /> : undefined}
      />
      <Waiting pending={pending} nameOf={nameOf} layout={layout} />
      <Approved approved={approved} nameOf={nameOf} layout={layout} nowMs={nowMs} />
      <Completed completed={completed} nameOf={nameOf} layout={layout} nowMs={nowMs} />
      <Declined
        declined={declined}
        nameOf={nameOf}
        layout={layout}
        othersFailed={pending.isError || approved.isError || completed.isError}
      />
      {layout === "phone" ? (
        <div className="mt-6">
          <CardRow
            icon={UsersRound}
            title={BROWSE_AND_REQUEST}
            line="The pages your household uses"
            to={PORTAL_HOME}
          />
        </div>
      ) : null}
    </ContentContainer>
  );
}
