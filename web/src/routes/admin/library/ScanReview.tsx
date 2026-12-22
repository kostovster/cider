import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link, useSearchParams } from "react-router";
import { skipToken, useQuery } from "@tanstack/react-query";
import {
  ChevronLeft,
  ChevronRight,
  CircleCheck,
  ClipboardCheck,
  LoaderCircle,
  SearchX,
  X,
} from "lucide-react";

import { api, ApiError, errorMessage, isNotFound } from "@/lib/api";
import type { ReviewItemView, ScanStatusView } from "@/lib/api";
import { useBackTo } from "@/hooks/useBackTo";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useScanStatus } from "@/hooks/useLibraryScan";
import { formatCount, formatCountOf } from "@/lib/format";
import { MEDIA } from "@/lib/libraryMedia";
import { queryKeys } from "@/lib/queryKeys";
import { itemSearch } from "@/lib/scanReview";
import { cn, unreachable } from "@/lib/utils";
import { EmptyState } from "@/components/primitives/empty-state";
import { ErrorState } from "@/components/primitives/error-state";
import { PageHeader } from "@/components/primitives/page-header";
import { PageTitle } from "@/components/primitives/page-title";
import { TableSkeleton } from "@/components/primitives/skeletons";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { DESKTOP_BUTTON } from "@/routes/admin/library/review-classes";
import { useReviewDecision } from "@/routes/admin/library/review-decision";
import {
  CandidateList,
  FileList,
  FolderSummary,
  RefusalPanel,
} from "@/routes/admin/library/review-evidence";
import { ReviewQueue } from "@/routes/admin/library/review-queue";
import { SearchAnotherTitle } from "@/routes/admin/library/review-search";
import { settingsHref } from "@/routes/admin/settings/sections";
import { PHONE_BLEED } from "@/routes/admin/shell/gutter";
import { useTaskScreen } from "@/routes/admin/shell/task-screen";

// The server's largest page: the queue lists the oldest rows, and the rest join as they resolve.
const QUEUE_LIMIT = 200;
// While a scan runs it sends new folders to review.
const QUEUE_POLL_MS = 10_000;
const HOME_PATH = "/admin";
// A linked row that is no longer pending answers this status.
const DECIDED = 409;

function rowKey(item: ReviewItemView): string {
  return [item.id, ...item.candidates.map((candidate) => candidate.id)].join(" ");
}

function scanProgress(scan: ScanStatusView): string {
  return scan.roots
    .flatMap((root) =>
      root.walk.phase === "scanning" && root.total !== null
        ? [
            `${MEDIA[root.media_type].word} ${formatCount(root.done)} of ${formatCountOf(root.total, { one: "folder", many: "folders" })}`,
          ]
        : [],
    )
    .join(", ");
}

function ScanStrip({ scan, layout }: { scan: ScanStatusView | undefined; layout: Layout }) {
  if (scan?.state !== "running") return null;
  const progress = scanProgress(scan);
  const spinner = (
    <LoaderCircle className="size-5 shrink-0 text-muted-foreground motion-safe:animate-spin" />
  );
  if (layout === "phone") {
    const running = progress === "" ? "Scan running." : `Scan running: ${progress}.`;
    return (
      <div
        role="status"
        className="-mt-0.75 flex items-center gap-3 rounded-xl border border-border bg-card p-4"
      >
        {spinner}
        <p className="min-w-0 flex-1 text-small">
          {`${running} New folders join this list as they are found.`}
        </p>
      </div>
    );
  }
  const detail = [progress, "new folders join this list as they are found"]
    .filter((part) => part !== "")
    .join(" · ");
  return (
    <div
      role="status"
      className="flex items-center gap-3 rounded-lg border border-border bg-card px-4 py-3"
    >
      {spinner}
      <p className="min-w-0 flex-1 text-body">
        <span className="font-medium">A scan is running</span>
        <span className="text-muted-foreground">{` · ${detail}`}</span>
      </p>
      <Link
        to={settingsHref("library", "library-scan")}
        className="shrink-0 text-body font-medium text-link"
      >
        Library scan
      </Link>
    </div>
  );
}

function isTyping(target: EventTarget | null): boolean {
  return (
    target instanceof HTMLElement &&
    (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))
  );
}

function Kbd({ children, primary = false }: { children: string; primary?: boolean }) {
  return (
    <kbd
      className={cn(
        "rounded-[4px] border px-1 font-mono text-caption font-medium",
        primary
          ? "border-primary-foreground/35 text-primary-foreground"
          : "border-input text-muted-foreground",
      )}
    >
      {children}
    </kbd>
  );
}

interface Neighbours {
  previous: (() => void) | null;
  next: (() => void) | null;
}

interface ReviewKeys {
  previous: (() => void) | null;
  next: (() => void) | null;
  skip: () => void;
  adopt: () => void;
}

function useReviewKeys(keys: ReviewKeys): void {
  const latest = useRef(keys);
  latest.current = keys;
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      const held = event.metaKey || event.ctrlKey || event.altKey || event.shiftKey;
      if (held || isTyping(event.target)) return;
      const { previous, next, skip, adopt } = latest.current;
      const actions: Record<string, (() => void) | null> = {
        k: previous,
        j: next,
        s: skip,
        a: adopt,
      };
      const action = actions[event.key.toLowerCase()];
      if (!action) return;
      event.preventDefault();
      action();
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);
}

interface BarProps {
  reason: string | null;
  pending: boolean;
  onSkip: () => void;
  onAdopt: () => void;
}

function PhoneActionBar({ reason, pending, onSkip, onAdopt }: BarProps) {
  return (
    <div
      data-slot="action-bar"
      data-reason={reason === null ? undefined : ""}
      className={cn(
        PHONE_BLEED,
        "sticky bottom-0 z-10 mt-6 border-t border-border bg-sidebar pr-(--inset-right) pb-[max(8px,var(--inset-bottom))] pl-(--inset-left)",
      )}
    >
      {reason !== null ? (
        <p className="flex h-(--action-bar-reason-height) items-end justify-end px-4 text-small text-muted-foreground">
          {reason}
        </p>
      ) : null}
      <div className="flex h-(--action-bar-height) items-end gap-2 px-4">
        <Button
          variant="outline"
          onClick={onSkip}
          disabled={pending}
          className="h-11 flex-1 text-body-m"
        >
          Skip
        </Button>
        <Button
          onClick={onAdopt}
          disabled={reason !== null || pending}
          className="h-11 flex-1 text-body-m"
        >
          Adopt
        </Button>
      </div>
    </div>
  );
}

function DesktopFooter({
  neighbours,
  reason,
  pending,
  onSkip,
  onAdopt,
}: BarProps & { neighbours: Neighbours }) {
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-border px-6 py-3">
      <Button
        variant="outline"
        onClick={neighbours.previous ?? undefined}
        disabled={neighbours.previous === null}
        className={DESKTOP_BUTTON}
      >
        <ChevronLeft aria-hidden />
        Previous <Kbd>K</Kbd>
      </Button>
      <Button
        variant="outline"
        onClick={neighbours.next ?? undefined}
        disabled={neighbours.next === null}
        className={DESKTOP_BUTTON}
      >
        Next <Kbd>J</Kbd>
      </Button>
      {/* Skip and Adopt stay together at the end, wrapping as one when the pane is narrow. */}
      <div className="ml-auto flex items-center gap-2">
        {reason !== null ? (
          <span className="text-small text-muted-foreground">{reason}</span>
        ) : null}
        <Button variant="outline" onClick={onSkip} disabled={pending} className={DESKTOP_BUTTON}>
          Skip <Kbd>S</Kbd>
        </Button>
        <Button onClick={onAdopt} disabled={reason !== null || pending} className={DESKTOP_BUTTON}>
          Adopt <Kbd primary>A</Kbd>
        </Button>
      </div>
    </div>
  );
}

function ItemPane({
  item,
  layout,
  neighbours,
}: {
  item: ReviewItemView;
  layout: Layout;
  neighbours: Neighbours;
}) {
  const [pickedId, setPickedId] = useState(item.candidates[0]?.id ?? null);
  const [searching, setSearching] = useState(false);
  const picked = item.candidates.find((candidate) => candidate.id === pickedId);
  const decision = useReviewDecision(item, picked);
  const { refusal, handleSkip, handleAdopt } = decision;
  useReviewKeys({ ...neighbours, skip: handleSkip, adopt: handleAdopt });

  const evidence = (
    <>
      <FolderSummary item={item} layout={layout} />
      {refusal ? (
        <RefusalPanel
          refusal={refusal}
          layout={layout}
          onSearch={refusal.kind === "running" ? null : () => setSearching(true)}
        />
      ) : null}
      <FileList item={item} layout={layout} />
      <CandidateList
        item={item}
        layout={layout}
        selectedId={pickedId}
        refusedId={decision.refusedId}
        onSelect={setPickedId}
        footer={
          <SearchAnotherTitle
            item={item}
            layout={layout}
            open={searching}
            onOpenChange={setSearching}
          />
        }
      />
    </>
  );
  const bar: BarProps = {
    reason: decision.adoptReason,
    pending: decision.pending,
    onSkip: handleSkip,
    onAdopt: handleAdopt,
  };

  if (layout === "phone") {
    return (
      <>
        <div className="flex-1">{evidence}</div>
        <PhoneActionBar {...bar} />
      </>
    );
  }
  return (
    <div className="flex min-w-0 flex-col">
      <div className="flex-1 p-6">{evidence}</div>
      <DesktopFooter neighbours={neighbours} {...bar} />
    </div>
  );
}

function PhoneTaskBar({ title, neighbours }: { title: string; neighbours: Neighbours | null }) {
  const step = "grid size-11 place-items-center rounded-full disabled:opacity-40";
  const goBack = useBackTo(HOME_PATH);
  return (
    <div
      className={cn(
        PHONE_BLEED,
        "sticky top-0 z-10 -mt-2 flex h-14 items-center border-b border-border bg-background px-1",
      )}
    >
      <Link
        to={HOME_PATH}
        onClick={goBack}
        aria-label="Close"
        className="grid size-11 place-items-center"
      >
        <X className="size-5.5" aria-hidden />
      </Link>
      {neighbours ? (
        <p className="flex-1 text-center text-body-m font-semibold">{title}</p>
      ) : (
        <PageTitle className="flex-1 text-center text-body-m">{title}</PageTitle>
      )}
      {neighbours ? (
        <>
          <button
            type="button"
            aria-label="Previous"
            className={step}
            onClick={neighbours.previous ?? undefined}
            disabled={neighbours.previous === null}
          >
            <ChevronLeft className="size-5.5" aria-hidden />
          </button>
          <button
            type="button"
            aria-label="Next"
            className={step}
            onClick={neighbours.next ?? undefined}
            disabled={neighbours.next === null}
          >
            <ChevronRight className="size-5.5" aria-hidden />
          </button>
        </>
      ) : null}
    </div>
  );
}

type Selection =
  | { kind: "row"; item: ReviewItemView; place: string; neighbours: Neighbours }
  | { kind: "loading" }
  | { kind: "gone"; decided: boolean }
  | { kind: "failed"; error: Error; retry: () => void }
  | { kind: "empty" };

type LinkedRow =
  | { kind: "none" }
  | { kind: "loading" }
  | { kind: "row"; item: ReviewItemView }
  | { kind: "gone"; decided: boolean }
  | { kind: "failed"; error: Error; retry: () => void };

const NO_LINKED_ROW = -1;
const NO_NEIGHBOURS: Neighbours = { previous: null, next: null };

function useLinkedRow(wanted: number | null): LinkedRow {
  const id = wanted !== null && Number.isSafeInteger(wanted) ? wanted : null;
  const linked = useQuery({
    queryKey: queryKeys.scanReviewItem(id ?? NO_LINKED_ROW),
    queryFn: id === null ? skipToken : ({ signal }) => api.getScanReviewItem(id, signal),
  });
  if (wanted === null) return { kind: "none" };
  if (id === null) return { kind: "gone", decided: false };
  if (linked.isError) {
    const { error } = linked;
    if (isNotFound(error)) return { kind: "gone", decided: false };
    if (error instanceof ApiError && error.status === DECIDED)
      return { kind: "gone", decided: true };
    return { kind: "failed", error, retry: () => void linked.refetch() };
  }
  return linked.data === undefined ? { kind: "loading" } : { kind: "row", item: linked.data };
}

interface IndexChoice {
  found: number;
  wanted: number | null;
  leftAt: number | null;
  linkedLeft: boolean;
  length: number;
}

function selectedIndex({ found, wanted, leftAt, linkedLeft, length }: IndexChoice): number | null {
  if (found >= 0) return found;
  if (wanted === null || linkedLeft) return 0;
  if (leftAt !== null) return Math.max(Math.min(leftAt, length - 1), 0);
  return null;
}

function linkedSelection(linked: LinkedRow): Selection {
  switch (linked.kind) {
    case "none":
    case "loading":
      return { kind: "loading" };
    case "row":
      return { kind: "row", item: linked.item, place: "Scan review", neighbours: NO_NEIGHBOURS };
    case "gone":
    case "failed":
      return linked;
    default:
      return unreachable(linked, `unknown linked row: ${JSON.stringify(linked)}`);
  }
}

interface Shown {
  id: number;
  listedAt: number | null;
}

type SetParams = ReturnType<typeof useSearchParams>[1];

function selectRow(setParams: SetParams, id: number): void {
  setParams(new URLSearchParams(itemSearch(id)), { replace: true });
}

interface ListedChoice {
  listed: readonly ReviewItemView[];
  index: number;
  total: number;
  setParams: SetParams;
}

function listedSelection({ listed, index, total, setParams }: ListedChoice): Selection {
  const item = listed[index];
  if (item === undefined) return { kind: "empty" };
  const neighbourAt = (at: number) => {
    const row = listed[at];
    return row ? () => selectRow(setParams, row.id) : null;
  };
  return {
    kind: "row",
    item,
    place: `${index + 1} of ${formatCount(total)}`,
    neighbours: { previous: neighbourAt(index - 1), next: neighbourAt(index + 1) },
  };
}

function shownBefore(shown: Shown | null, wanted: number | null): Shown | null {
  return shown?.id === wanted ? shown : null;
}

interface LinkedChoice {
  wanted: number | null;
  found: number;
  leftAt: number | null;
  loaded: boolean;
}

function linkedWanted({ wanted, found, leftAt, loaded }: LinkedChoice): number | null {
  return loaded && found < 0 && leftAt === null ? wanted : null;
}

function useQueueSelection(items: readonly ReviewItemView[] | undefined, total: number): Selection {
  const [params, setParams] = useSearchParams();
  const shown = useRef<Shown | null>(null);
  const raw = params.get("item");
  const wanted = raw === null ? null : Number(raw);
  const listed = items ?? [];
  const found = listed.findIndex((row) => row.id === wanted);
  const before = shownBefore(shown.current, wanted);
  const leftAt = before?.listedAt ?? null;
  const linked = useLinkedRow(linkedWanted({ wanted, found, leftAt, loaded: items !== undefined }));
  const linkedLeft = before !== null && linked.kind === "gone";
  const index = selectedIndex({ found, wanted, leftAt, linkedLeft, length: listed.length });
  const selection =
    index === null ? linkedSelection(linked) : listedSelection({ listed, index, total, setParams });
  const onScreen = selection.kind === "row" ? selection.item : undefined;
  const handedOver = index !== null && found < 0 && raw !== null;
  useEffect(() => {
    if (onScreen === undefined) return;
    shown.current = { id: onScreen.id, listedAt: index };
    if (handedOver) selectRow(setParams, onScreen.id);
  }, [onScreen, index, handedOver, setParams]);
  return selection;
}

function LinkNotice({ decided, queued }: { decided: boolean; queued: boolean }) {
  return (
    <EmptyState
      icon={decided ? CircleCheck : SearchX}
      title={decided ? "Already decided" : "No such folder"}
      description={
        decided
          ? "This folder was adopted or skipped, so nothing is left to decide."
          : "No folder in the review queue has this link."
      }
      action={
        queued ? (
          <Button asChild variant="outline">
            <Link to={{ search: "" }} replace>
              Review the oldest folder
            </Link>
          </Button>
        ) : null
      }
    />
  );
}

function SelectionPane({
  selection,
  layout,
  queued,
}: {
  selection: Exclude<Selection, { kind: "empty" }>;
  layout: Layout;
  queued: boolean;
}) {
  if (selection.kind === "row") {
    const { item, neighbours } = selection;
    return <ItemPane key={rowKey(item)} item={item} layout={layout} neighbours={neighbours} />;
  }
  let content: ReactNode;
  if (selection.kind === "loading") {
    content = <TableSkeleton rows={4} columns={2} />;
  } else if (selection.kind === "gone") {
    content = <LinkNotice decided={selection.decided} queued={queued} />;
  } else {
    content = (
      <ErrorState
        message={errorMessage(selection.error, "Failed to load the linked folder.")}
        onRetry={selection.retry}
      />
    );
  }
  return layout === "phone" ? content : <div className="p-6">{content}</div>;
}

// The scan's last tick may send folders to review after the last poll, so the
// queue is read once more when the scan stops running.
function useReviewQueue(running: boolean) {
  const page = useQuery({
    queryKey: queryKeys.scanReview(),
    queryFn: ({ signal }) => api.listScanReview({ limit: QUEUE_LIMIT }, signal),
    refetchInterval: running ? QUEUE_POLL_MS : false,
  });
  const refetchQueue = page.refetch;
  const wasRunning = useRef(running);
  useEffect(() => {
    // refetch never rejects: a failed read lands in the query state (`isError`).
    if (wasRunning.current && !running) void refetchQueue();
    wasRunning.current = running;
  }, [running, refetchQueue]);
  return page;
}

function QueueBody({
  selection,
  layout,
  items,
  total,
}: {
  selection: Selection;
  layout: Layout;
  items: readonly ReviewItemView[];
  total: number;
}) {
  if (selection.kind === "empty") {
    return (
      <EmptyState
        icon={ClipboardCheck}
        title="Nothing needs review"
        description="Every scanned item was matched automatically or already resolved."
      />
    );
  }
  const pane = <SelectionPane selection={selection} layout={layout} queued={items.length > 0} />;
  if (layout === "phone") return pane;
  return (
    <Card className="grid min-h-190 grid-cols-[280px_1fr] gap-0 overflow-hidden py-0 xl:grid-cols-[360px_1fr]">
      <ReviewQueue
        items={items}
        total={total}
        selectedId={selection.kind === "row" ? selection.item.id : null}
      />
      {pane}
    </Card>
  );
}

/**
 * The scan review screen: the folders the scan could not match, oldest first,
 * each with its files and ranked candidates, to Adopt one or Skip the folder.
 * The selected folder is kept in the URL. Desktop lists the queue beside the
 * evidence; the phone shows one folder at a time with a sticky Skip and Adopt bar.
 */
export function ScanReview() {
  useTaskScreen();
  const layout = useLayout();

  const scan = useScanStatus();
  const running = scan.data?.state === "running";
  const page = useReviewQueue(running);

  const items = page.data?.items ?? [];
  const total = page.data?.total ?? 0;
  const selection = useQueueSelection(page.data?.items, total);

  const subtitle = `${formatCountOf(total, { one: "folder", many: "folders" })} to review`;
  let body: ReactNode;
  if (page.isPending) {
    body = <TableSkeleton rows={4} columns={2} />;
  } else if (page.isError) {
    body = (
      <ErrorState
        message={errorMessage(page.error, "Failed to load the review queue.")}
        onRetry={() => void page.refetch()}
      />
    );
  } else {
    body = <QueueBody selection={selection} layout={layout} items={items} total={total} />;
  }

  if (layout === "phone") {
    return (
      // At least a screen tall, so the action bar rests on the bottom edge of a short page.
      <section className="flex min-h-[calc(100dvh-0.5rem)] flex-col gap-4">
        <PhoneTaskBar
          title={selection.kind === "row" ? selection.place : "Scan review"}
          neighbours={selection.kind === "row" ? selection.neighbours : null}
        />
        <ScanStrip scan={scan.data} layout={layout} />
        <div className="flex flex-1 flex-col">{body}</div>
      </section>
    );
  }
  return (
    // The running scan's strip sits 16 px from the title and from the queue, as drawn.
    <section className={cn("flex flex-col", running ? "gap-4" : "gap-6")}>
      <PageHeader
        title="Scan review"
        back={{ label: "Home", to: HOME_PATH }}
        description={page.data ? subtitle : undefined}
      />
      <ScanStrip scan={scan.data} layout={layout} />
      {body}
    </section>
  );
}
