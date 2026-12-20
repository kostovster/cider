import { useState } from "react";
import { Link } from "react-router";
import { useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { ChevronLeft, Search, ShieldCheck } from "lucide-react";

import { api } from "@/lib/api";
import type { BlocklistEntryView } from "@/lib/api";
import { expires, expiryLine, matchesQuery, reasonLabel } from "@/lib/blocklist";
import { formatCount, formatCountOf, formatUnixDayMonth } from "@/lib/format";
import { queryKeys } from "@/lib/queryKeys";
import { runBulk } from "@/lib/runBulk";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useLibraryList, type Lens } from "@/hooks/useLibraryList";
import { LensChips } from "@/components/blocks/lens-chips";
import { QueryBand } from "@/components/blocks/query-band";
import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { EmptyState } from "@/components/primitives/empty-state";
import { Heading } from "@/components/primitives/heading";
import { PageHeader } from "@/components/primitives/page-header";
import { RowError } from "@/components/primitives/row-error";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { settingsSection } from "@/routes/admin/settings/sections";

type Show = "all" | "expiring" | "staying";

const LENSES: readonly [Lens<BlocklistEntryView, Show>, ...Lens<BlocklistEntryView, Show>[]] = [
  { value: "all", label: "All", keeps: () => true },
  { value: "expiring", label: "Expiring", keeps: expires },
  { value: "staying", label: "Staying", keeps: (entry) => !expires(entry) },
];

const BLOCKLIST_PAGE = 50;

const RELEASES = { one: "release", many: "releases" } as const;
const SEARCH = "Search titles and releases";
const DOWNLOADING = settingsSection("downloading");
const BACK = { label: DOWNLOADING.label, to: DOWNLOADING.path } as const;

const TARGET_ROUTE: Readonly<Record<string, string>> = {
  movie: "/admin/movies",
  series: "/admin/series",
  album: "/admin/albums",
};

function releaseName(entry: BlocklistEntryView): string {
  return entry.title ?? entry.release_id;
}

function targetName(entry: BlocklistEntryView): string {
  return entry.target_title ?? releaseName(entry);
}

function targetLink(entry: BlocklistEntryView): string | null {
  const route = entry.target_kind ? TARGET_ROUTE[entry.target_kind] : undefined;
  return route && entry.target_id != null && entry.target_title
    ? `${route}/${entry.target_id}`
    : null;
}

function fate(entry: BlocklistEntryView, layout: Layout): string {
  const blocked = formatUnixDayMonth(entry.blocklisted_at);
  return (
    expiryLine(entry) ??
    (layout === "desktop" ? `Stays · blocked ${blocked}` : `Blocked ${blocked}`)
  );
}

interface Unblocking {
  readonly pending: (releaseId: string) => boolean;
  readonly errors: ReadonlyMap<string, unknown>;
  readonly one: (entry: BlocklistEntryView) => void;
}

function Target({ entry }: { entry: BlocklistEntryView }) {
  const to = targetLink(entry);
  return to === null ? (
    <span className="block truncate text-body font-medium">{targetName(entry)}</span>
  ) : (
    <Link
      to={to}
      className="block truncate rounded-sm text-body font-medium outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring"
    >
      {targetName(entry)}
    </Link>
  );
}

function UnblockButton({
  entry,
  unblocking,
  layout,
}: {
  entry: BlocklistEntryView;
  unblocking: Unblocking;
  layout: Layout;
}) {
  const pending = unblocking.pending(entry.release_id);
  return (
    <Button
      variant={layout === "desktop" ? "outline" : "ghost"}
      className={
        layout === "desktop"
          ? DESKTOP_ROW_ACTION
          : "h-11 px-2.25 text-body-m text-link hover:bg-transparent hover:text-link"
      }
      disabled={pending}
      aria-label={`Unblock ${releaseName(entry)}`}
      onClick={() => unblocking.one(entry)}
    >
      {pending ? "Unblocking…" : "Unblock"}
    </Button>
  );
}

function RowFailure({ entry, unblocking }: { entry: BlocklistEntryView; unblocking: Unblocking }) {
  const error = unblocking.errors.get(entry.release_id);
  return error === undefined ? null : (
    <div className="px-4 pb-2.5">
      <RowError error={error} fallback={`${releaseName(entry)} could not be unblocked.`} />
    </div>
  );
}

function DesktopRow({ entry, unblocking }: { entry: BlocklistEntryView; unblocking: Unblocking }) {
  return (
    <li className="border-t border-border first:border-t-0">
      <div className="grid min-h-16 grid-cols-[minmax(0,1fr)_196px_128px_84px] items-center gap-3 px-4 py-2.5">
        <div className="min-w-0">
          <Target entry={entry} />
          <p className="truncate font-mono text-small text-muted-foreground">
            {releaseName(entry)}
          </p>
        </div>
        <div className="min-w-0 text-small">
          <p>{reasonLabel(entry.reason)}</p>
          {entry.indexer == null ? null : (
            <p className="truncate text-muted-foreground">{entry.indexer}</p>
          )}
        </div>
        <span className="text-small text-muted-foreground tabular-nums">
          {fate(entry, "desktop")}
        </span>
        <span className="flex justify-end">
          <UnblockButton entry={entry} unblocking={unblocking} layout="desktop" />
        </span>
      </div>
      <RowFailure entry={entry} unblocking={unblocking} />
    </li>
  );
}

function PhoneRow({ entry, unblocking }: { entry: BlocklistEntryView; unblocking: Unblocking }) {
  return (
    <li className="border-b border-border last:border-b-0">
      <div className="flex min-h-19 items-center gap-2 py-2.5 pr-1 pl-4">
        <div className="min-w-0 flex-1">
          <p className="truncate text-body-m font-medium">{targetName(entry)}</p>
          <p className="truncate font-mono text-caption text-muted-foreground">
            {releaseName(entry)}
          </p>
          <p className="text-small text-muted-foreground">
            {reasonLabel(entry.reason)} · {fate(entry, "phone")}
          </p>
        </div>
        <UnblockButton entry={entry} unblocking={unblocking} layout="phone" />
      </div>
      <RowFailure entry={entry} unblocking={unblocking} />
    </li>
  );
}

interface Failure {
  readonly failed: number;
  readonly total: number;
  readonly error: unknown;
}

function without<K, V>(map: ReadonlyMap<K, V>, key: K): Map<K, V> {
  const next = new Map(map);
  next.delete(key);
  return next;
}

function useUnblocking() {
  const queryClient = useQueryClient();
  const { confirm, dialog } = useConfirmDialog();
  const [single, setSingle] = useState<ReadonlySet<string>>(new Set());
  const [run, setRun] = useState<ReadonlySet<string> | null>(null);
  const [errors, setErrors] = useState<ReadonlyMap<string, unknown>>(new Map());
  const [failure, setFailure] = useState<Failure | null>(null);

  const pending = (releaseId: string) => single.has(releaseId) || run?.has(releaseId) === true;
  const refresh = () => {
    // invalidateQueries never rejects; a failed refetch shows on the page's own read.
    void queryClient.invalidateQueries({ queryKey: queryKeys.blocklist() });
  };

  const unblock = async (entry: BlocklistEntryView) => {
    setSingle((current) => new Set(current).add(entry.release_id));
    setErrors((current) => without(current, entry.release_id));
    try {
      await api.deleteBlocklist(entry.release_id);
      toast.success(`Unblocked ${releaseName(entry)}`);
      refresh();
    } catch (error) {
      setErrors((current) => new Map(current).set(entry.release_id, error));
    } finally {
      setSingle((current) => {
        const next = new Set(current);
        next.delete(entry.release_id);
        return next;
      });
    }
  };

  const runUnblockAll = async (matched: readonly BlocklistEntryView[]) => {
    const count = matched.length;
    try {
      await confirm({
        title: `Unblock ${formatCountOf(count, RELEASES)}?`,
        description: `cider may grab ${count === 1 ? "it" : "them"} again.`,
        confirmLabel: "Unblock",
      });
    } catch {
      // Cancelled: nothing was sent.
      return;
    }
    // A release a single Unblock already sends is skipped, so none is sent twice.
    const ids = matched.map((entry) => entry.release_id).filter((id) => !pending(id));
    setRun(new Set(ids));
    setFailure(null);
    const result = await runBulk({ ids, action: (releaseId) => api.deleteBlocklist(releaseId) });
    setRun(null);
    if (result.succeeded.length > 0) {
      toast.success(`Unblocked ${formatCountOf(result.succeeded.length, RELEASES)}`);
    }
    const [firstFailure] = result.failed;
    if (firstFailure !== undefined) {
      setFailure({ failed: result.failed.length, total: ids.length, error: firstFailure.error });
    }
    refresh();
  };

  const unblocking: Unblocking = {
    pending,
    errors,
    // Fire-and-forget is safe: unblock shows every failure under its row.
    one: (entry) => void unblock(entry),
  };
  return {
    unblocking,
    running: run !== null,
    failure,
    // Fire-and-forget is safe: runUnblockAll shows every failure above the list.
    handleUnblockAll: (matched: readonly BlocklistEntryView[]) => void runUnblockAll(matched),
    dialog,
  };
}

function UnblockAllButton({
  count,
  running,
  onClick,
}: {
  count: number;
  running: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      disabled={running}
      onClick={onClick}
      className="flex h-11 items-center self-start rounded-sm text-left text-body-m font-medium text-link outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50 lg:ml-auto lg:h-9 lg:self-auto lg:text-body"
    >
      {running ? "Unblocking…" : `Unblock all ${formatCount(count)}`}
    </button>
  );
}

function BlocklistHeader({ layout }: { layout: Layout }) {
  if (layout === "phone") {
    return <PageHeader title="Blocklist" back={BACK} />;
  }
  return (
    <header className="mb-2 flex flex-col">
      <Link
        to={BACK.to}
        className="inline-flex h-5 w-fit items-center gap-1 rounded-sm text-small text-muted-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <ChevronLeft aria-hidden className="size-4" />
        {BACK.label}
      </Link>
      <Heading level={2} className="mt-3">
        Blocklist
      </Heading>
    </header>
  );
}

function usePage(key: string): { readonly shown: number; readonly more: () => void } {
  const [page, setPage] = useState({ key, shown: BLOCKLIST_PAGE });
  // A new search or lens starts again at the first page.
  if (page.key !== key) {
    setPage({ key, shown: BLOCKLIST_PAGE });
  }
  const shown = page.key === key ? page.shown : BLOCKLIST_PAGE;
  return { shown, more: () => setPage({ key, shown: shown + BLOCKLIST_PAGE }) };
}

/**
 * Settings › Downloading › Blocklist: the blocked releases, 50 at a time, searched
 * and narrowed in the URL; Unblock per row and Unblock all over every release the
 * search and the lens match, the rows not shown yet included.
 */
export function Blocklist() {
  const layout = useLayout();
  const list = useLibraryList<BlocklistEntryView, Show>({
    queryKey: queryKeys.blocklist(),
    queryFn: (signal) => api.listBlocklist(signal),
    lenses: LENSES,
    matches: matchesQuery,
  });
  const page = usePage(`${list.lens}\n${list.search}`);
  const { unblocking, running, failure, handleUnblockAll, dialog } = useUnblocking();

  return (
    <div className="flex flex-col gap-4">
      <BlocklistHeader layout={layout} />
      <div className="flex flex-col gap-3 lg:flex-row lg:items-center">
        <div className="relative lg:w-80 lg:shrink-0">
          <Search
            aria-hidden
            className="pointer-events-none absolute top-1/2 left-3 size-5 -translate-y-1/2 text-muted-foreground lg:size-4"
          />
          <Input
            type="search"
            aria-label={SEARCH}
            placeholder={SEARCH}
            value={list.search}
            onChange={(event) => list.setSearch(event.target.value)}
            className="h-11 pl-10 text-body-m lg:h-9 lg:pl-9 lg:text-body"
          />
        </div>
        <LensChips label="Show" lenses={list.chips} value={list.lens} onChange={list.setLens} />
        {list.visible.length === 0 ? null : (
          <UnblockAllButton
            count={list.visible.length}
            running={running}
            onClick={() => handleUnblockAll(list.visible)}
          />
        )}
      </div>
      {failure === null ? null : (
        <RowError
          error={failure.error}
          fallback={`${formatCount(failure.failed)} of ${formatCount(failure.total)} could not be unblocked.`}
        />
      )}
      <QueryBand
        query={list.query}
        title="Couldn't load the blocklist"
        loading={<Skeleton aria-hidden className="h-40 w-full rounded-lg" />}
        fallbackMessage="The blocklist could not be read."
      >
        {(entries) => {
          if (entries.length === 0) {
            return (
              <EmptyState
                icon={ShieldCheck}
                title="Nothing blocked"
                description="Releases cider won't grab again show here."
              />
            );
          }
          if (list.visible.length === 0) {
            return (
              <p className="py-6 text-center text-body-m text-muted-foreground lg:text-body">
                No blocked release matches.
              </p>
            );
          }
          const Row = layout === "desktop" ? DesktopRow : PhoneRow;
          const rows = list.visible.slice(0, page.shown);
          const left = list.visible.length - rows.length;
          const next = Math.min(left, BLOCKLIST_PAGE);
          return (
            <div className={CARD_SURFACE}>
              <ul role="list" aria-label="Blocked releases">
                {rows.map((entry) => (
                  <Row key={entry.release_id} entry={entry} unblocking={unblocking} />
                ))}
              </ul>
              {left === 0 ? null : (
                <button
                  type="button"
                  onClick={page.more}
                  className="flex min-h-14 w-full items-center justify-center border-t border-border px-4 text-body-m font-medium text-link outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset lg:min-h-12 lg:text-body"
                >
                  {layout === "desktop" && left > BLOCKLIST_PAGE
                    ? `Show ${formatCount(next)} more · ${formatCount(left)} left`
                    : `Show ${formatCount(next)} more`}
                </button>
              )}
            </div>
          );
        }}
      </QueryBand>
      {dialog}
    </div>
  );
}
