import { useEffect, useMemo, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Inbox, Package, Search as SearchIcon, Settings, TriangleAlert, X } from "lucide-react";
import { Link } from "react-router";

import { api, ApiError, errorMessage } from "@/lib/api";
import type {
  GrabAlbumRequest,
  GrabSeriesRequest,
  IndexerFailureView,
  IndexerView,
  LibraryMediaView,
  QualityProfileView,
  ReleaseSearchView,
  ReleaseView,
  SearchParams,
  SkippedSourceView,
} from "@/lib/api";
import { skippedReason } from "@/lib/connections";
import { TITLE_LIBRARY } from "@/lib/libraryMedia";
import { queries } from "@/lib/queries";
import { queryKeys } from "@/lib/queryKeys";
import { formatBytes, formatList, formatReleaseAge, lowerFirst } from "@/lib/format";
import { profileWantsLabel, releaseTierLabel } from "@/lib/movieMeta";
import { seasonName } from "@/lib/seasons";
import { BLOCKLISTED } from "@/lib/status";
import { cn, unreachable } from "@/lib/utils";
import { invalidateLibrary } from "@/lib/ws";
import { useDownloadsNotice } from "@/hooks/useDownloadsNotice";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { EmptyState } from "@/components/primitives/empty-state";
import { ErrorState } from "@/components/primitives/error-state";
import { StatusChip } from "@/components/primitives/status-chip";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Dialog,
  DialogBody,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { settingsHref } from "@/routes/admin/settings/sections";

export type ReleaseTarget =
  | { kind: "movie"; id: number }
  | { kind: "series"; id: number }
  | { kind: "season"; seriesId: number; seasonNumber: number }
  | { kind: "episode"; seriesId: number; episodeId: number }
  | { kind: "album"; artistId: number; albumId: number }
  | { kind: "query"; text: string; category?: string; indexers?: string[] };

// The server serves the releases best match first, and the picker keeps that order.
const ORDER_CAPTION = "Best match first";

const CATEGORIES: ReadonlyArray<{ label: string; value: string; code: string }> = [
  { label: "All", value: "all", code: "" },
  { label: "Movies", value: "movies", code: "2000" },
  { label: "TV", value: "tv", code: "5000" },
  { label: "Music", value: "music", code: "3000" },
  { label: "Anime", value: "anime", code: "5070" },
];

function categoryCode(value: string): string {
  return CATEGORIES.find((c) => c.value === value)?.code ?? "";
}

const USENET_INDEXER_KIND = "newznab";

// Fewer seeders than this read in the missing tone: a grab may stall.
const FEW_SEEDERS = 20;

const PHONE_ACTION = "h-11 px-4 py-0 text-body-m font-medium";
const GRABBING = "Grabbing…";
const GRABBED = "Grabbed";
const INTERNAL_ERROR = 500;
// The one refusal a grab route answers 409: the copy is already downloading for the title.
const CONFLICT = 409;

function targetQueryKey(target: ReleaseTarget): readonly unknown[] {
  switch (target.kind) {
    case "movie":
      return queryKeys.releasePicker.movie(target.id);
    case "series":
      return queryKeys.releasePicker.series(target.id);
    case "season":
      return queryKeys.releasePicker.season(target.seriesId, target.seasonNumber);
    case "episode":
      return queryKeys.releasePicker.episode(target.seriesId, target.episodeId);
    case "album":
      return queryKeys.releasePicker.album(target.artistId, target.albumId);
    case "query":
      return queryKeys.releasePicker.query(target);
  }
}

function runSearch(target: ReleaseTarget, signal?: AbortSignal): Promise<ReleaseSearchView> {
  switch (target.kind) {
    case "movie":
      return api.searchMovie(target.id);
    case "series":
      return api.searchSeries(target.id);
    case "season":
      return api.searchSeason(target.seriesId, target.seasonNumber);
    case "episode":
      return api.searchEpisode(target.seriesId, target.episodeId);
    case "album":
      return api.searchAlbum(target.artistId, target.albumId);
    case "query": {
      const params: SearchParams = {
        query: target.text,
        ...(target.category ? { category: target.category } : {}),
        ...(target.indexers && target.indexers.length > 0
          ? { indexers: target.indexers.join(",") }
          : {}),
      };
      return api.search(params, signal);
    }
  }
}

// A free-text grab names no title, so it changes no library.
function grabLibrary(target: ReleaseTarget): LibraryMediaView | null {
  return target.kind === "query" ? null : TITLE_LIBRARY[target.kind];
}

export interface ReleasePickerProps {
  target: ReleaseTarget;
  /** What a grab's notice names; the release itself for a `query` target, which names no title. */
  subject?: string;
  /**
   * Search at once rather than behind a Search now button. Pass `true` only
   * where opening the picker already asks for the search.
   */
  autoSearch?: boolean;
  /** What a pick does to the files the title holds, said above the results; none for a title with none. */
  replaces?: string | undefined;
  /** Shows the free-text, category and indexer controls of a `query` target. */
  showQueryControls?: boolean;
  onQueryChange?: (next: { text: string; category?: string; indexers?: string[] }) => void;
}

export function ReleasePicker({
  target,
  subject,
  autoSearch = false,
  replaces,
  showQueryControls = false,
  onQueryChange,
}: ReleasePickerProps) {
  // An entity search runs only on an explicit request: a live indexer search
  // on every page open risks an indexer ban and matches no intent.
  const [requestedInternal, setRequestedInternal] = useState(false);
  const requested = autoSearch || requestedInternal || target.kind === "query";
  const enabled = requested && (target.kind !== "query" || target.text.length > 0);
  const search = useQuery({
    queryKey: targetQueryKey(target),
    queryFn: ({ signal }) => runSearch(target, signal),
    enabled,
  });

  if (target.kind !== "query" && !requested) {
    return (
      <EmptyState
        icon={SearchIcon}
        title="Search releases"
        description={`Search the enabled indexers for ${targetLabel(target)}.`}
        action={<Button onClick={() => setRequestedInternal(true)}>Search now</Button>}
      />
    );
  }

  return (
    <div className="flex flex-col gap-4">
      {target.kind === "query" && showQueryControls ? (
        <QueryControls target={target} {...(onQueryChange ? { onChange: onQueryChange } : {})} />
      ) : null}
      <ReleaseResults
        target={target}
        subject={subject}
        query={search}
        enabled={enabled}
        replaces={replaces}
      />
    </div>
  );
}

const DIALOG_TITLE = "Releases";

interface ReleasePickerDialogProps {
  target: ReleaseTarget | null;
  subject: string;
  // The title's quality profile, named with what it wants on the desktop.
  profileId?: number;
  replaces?: string | undefined;
  onClose: () => void;
}

/**
 * The picker as a dialog that searches as it opens: 1112 px wide from `lg`,
 * a full-screen task view with Close at the top below it.
 */
export function ReleasePickerDialog({
  target,
  subject,
  profileId,
  replaces,
  onClose,
}: ReleasePickerDialogProps) {
  const layout = useLayout();
  const profiles = useQuery({
    ...queries.qualityProfiles(),
    enabled: target !== null && profileId !== undefined && layout === "desktop",
  });
  const profile = profiles.data?.find((p) => p.id === profileId);
  const open = target !== null;
  const picker = target ? (
    <ReleasePicker target={target} subject={subject} autoSearch replaces={replaces} />
  ) : null;

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) {
          onClose();
        }
      }}
    >
      {layout === "desktop" ? (
        <DialogContent
          scrollBody
          showCloseButton={false}
          className="top-12 left-content-center max-h-[calc(100dvh-6rem)] max-w-[min(1112px,calc(100%-var(--sidebar-width)-2rem))] translate-y-0 gap-0 p-0 sm:max-w-[min(1112px,calc(100%-var(--sidebar-width)-2rem))]"
        >
          <DialogHeader chrome={false} className="flex-row items-start gap-4 px-6 pt-5 text-left">
            <div className="min-w-0 flex-1">
              <DialogTitle className="text-section">{DIALOG_TITLE}</DialogTitle>
              <DialogDescription className="mt-1 text-body text-muted-foreground">
                {profileLine(subject, profile)}
              </DialogDescription>
            </div>
            <DialogClose asChild>
              <Button variant="ghost" size="icon" aria-label="Close">
                <X className="size-4" />
              </Button>
            </DialogClose>
          </DialogHeader>
          <DialogBody className="mx-0 my-0 px-6 pt-4 pb-4">{picker}</DialogBody>
        </DialogContent>
      ) : (
        <DialogContent
          showCloseButton={false}
          className="top-0 left-0 flex h-dvh max-h-none w-full max-w-none translate-x-0 translate-y-0 flex-col gap-0 rounded-none border-0 bg-background p-0 sm:max-w-none"
        >
          <DialogHeader
            chrome={false}
            className="h-14 shrink-0 flex-row items-center gap-0 border-b border-border px-1 pr-[calc(0.25rem+var(--inset-right))] pl-[calc(0.25rem+var(--inset-left))] text-center"
          >
            <DialogClose asChild>
              <Button variant="ghost" aria-label="Close" className="size-11 rounded-full p-0">
                <X className="size-5.5" />
              </Button>
            </DialogClose>
            <div className="min-w-0 flex-1">
              <DialogTitle className="truncate text-body font-semibold">{DIALOG_TITLE}</DialogTitle>
              <DialogDescription className="truncate text-caption text-muted-foreground">
                {subject}
              </DialogDescription>
            </div>
            {/* Keeps the title centred between two 44 px slots, as drawn. */}
            <span aria-hidden className="size-11 shrink-0" />
          </DialogHeader>
          <div className="min-h-0 flex-1 overflow-y-auto px-[calc(1rem+var(--inset-right))] pt-2 pb-[calc(1rem+var(--inset-bottom))] pl-[calc(1rem+var(--inset-left))]">
            {picker}
          </div>
        </DialogContent>
      )}
    </Dialog>
  );
}

function profileLine(subject: string, profile: QualityProfileView | undefined): string {
  if (!profile) {
    return subject;
  }
  const wants = profileWantsLabel(profile);
  return `${subject} · ${profile.name} ${lowerFirst(wants)}`;
}

function QueryControls({
  target,
  onChange,
}: {
  target: Extract<ReleaseTarget, { kind: "query" }>;
  onChange?: (next: { text: string; category?: string; indexers?: string[] }) => void;
}) {
  const [draft, setDraft] = useState(target.text);
  const categoryValue = CATEGORIES.find((c) => c.code === (target.category ?? ""))?.value ?? "all";
  const selectedIndexers = target.indexers ?? [];

  const indexersQuery = useQuery(queries.indexers());
  const enabledIndexers = (indexersQuery.data ?? []).filter((i) => i.enabled);

  const emit = (next: { text?: string; category?: string; indexers?: string[] }) => {
    const category = next.category ?? target.category;
    onChange?.({
      text: next.text ?? target.text,
      ...(category ? { category } : {}),
      indexers: next.indexers ?? selectedIndexers,
    });
  };

  const handleToggleIndexer = (name: string) => {
    const next = selectedIndexers.includes(name)
      ? selectedIndexers.filter((n) => n !== name)
      : [...selectedIndexers, name];
    emit({ indexers: next });
  };

  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        emit({ text: draft.trim() });
      }}
      className="flex flex-col gap-3"
    >
      <div className="flex flex-wrap items-end gap-3">
        <div className="min-w-0 flex-1">
          <Label htmlFor="release-query">Query</Label>
          <Input
            id="release-query"
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            placeholder="Search the enabled indexers…"
          />
        </div>
        <div className="w-40">
          <Label htmlFor="release-category">Category</Label>
          <Select
            value={categoryValue}
            onValueChange={(value) => emit({ category: categoryCode(value) })}
          >
            <SelectTrigger id="release-category">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {CATEGORIES.map((c) => (
                <SelectItem key={c.value} value={c.value}>
                  {c.label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
        <Button type="submit">Search</Button>
      </div>

      {enabledIndexers.length > 0 ? (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-sm text-muted-foreground">Indexers:</span>
          {enabledIndexers.map((indexer: IndexerView) => {
            const active = selectedIndexers.length === 0 || selectedIndexers.includes(indexer.name);
            return (
              <Badge
                key={indexer.id}
                variant="outline"
                className={cn("cursor-pointer", active && "border-link bg-link text-background")}
                role="button"
                tabIndex={0}
                aria-pressed={active}
                onClick={() => handleToggleIndexer(indexer.name)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    handleToggleIndexer(indexer.name);
                  }
                }}
              >
                {indexer.name}
              </Badge>
            );
          })}
        </div>
      ) : null}
    </form>
  );
}

function targetLabel(target: ReleaseTarget): string {
  switch (target.kind) {
    case "movie":
      return "this movie";
    case "series":
      return "this series";
    case "season":
      return seasonName(target.seasonNumber).toLowerCase();
    case "episode":
      return "this episode";
    case "album":
      return "this album";
    case "query":
      return target.text || "your query";
  }
}

function ReleaseResults({
  target,
  subject,
  query,
  enabled,
  replaces,
}: {
  target: ReleaseTarget;
  subject: string | undefined;
  query: ReturnType<typeof useQuery<ReleaseSearchView, unknown>>;
  enabled: boolean;
  replaces: string | undefined;
}) {
  const layout = useLayout();
  const outcome = query.data;

  // The indexer list names the Usenet indexers and tells an empty result that
  // queried no indexer from one where nothing matched.
  const indexersQuery = useQuery({ ...queries.indexers(), enabled });
  const usenetIndexers = useMemo(
    () =>
      new Set(
        (indexersQuery.data ?? [])
          .filter((indexer) => indexer.kind === USENET_INDEXER_KIND)
          .map((indexer) => indexer.name),
      ),
    [indexersQuery.data],
  );
  const sources = useMemo(
    () => [...new Set((outcome?.releases ?? []).flatMap((row) => row.indexers))],
    [outcome],
  );

  if (!enabled) {
    return (
      <EmptyState
        icon={SearchIcon}
        title="Search any release"
        description="Enter a query to search the enabled indexers."
      />
    );
  }

  if (query.isError) {
    // An internal error's message is about the server, not this search: name the search.
    const message =
      query.error instanceof ApiError && query.error.status !== INTERNAL_ERROR
        ? query.error.message
        : `The search for ${targetLabel(target)} could not run.`;
    return (
      <ErrorState
        title="Release search failed"
        message={message}
        // refetch never rejects; a failure renders this error state again.
        onRetry={() => void query.refetch()}
      />
    );
  }

  const failures = outcome?.failures ?? [];
  const skipped = outcome?.skipped ?? [];
  const noIndexersConfigured =
    indexersQuery.isSuccess && (indexersQuery.data ?? []).filter((i) => i.enabled).length === 0;
  const rows = outcome?.releases ?? [];

  return (
    <div className={cn("flex flex-col gap-4", layout === "desktop" ? "text-body" : "text-body-m")}>
      {failures.length > 0 ? <FailedIndexers failures={failures} /> : null}
      {skipped.length > 0 ? <SkippedSources skipped={skipped} /> : null}
      {query.isLoading ? (
        <ResultsSkeleton />
      ) : rows.length === 0 ? (
        noIndexersConfigured ? (
          <EmptyState
            icon={Settings}
            title="No indexers configured"
            description="Enable an indexer in settings before searching for releases."
            action={
              <Link
                to={settingsHref("sources", "indexers")}
                className="text-sm font-medium text-link hover:underline"
              >
                Open indexer settings
              </Link>
            }
          />
        ) : (
          <EmptyState
            icon={Inbox}
            title="No releases found"
            description={`No releases matched ${targetLabel(target)}.`}
          />
        )
      ) : (
        <div className={cn("flex flex-col", layout === "desktop" ? "gap-3" : "gap-2")}>
          <div
            className={cn(
              "flex flex-wrap gap-x-3 gap-y-1",
              layout === "desktop" ? "items-center" : "items-baseline gap-x-2",
            )}
          >
            <span className={cn("font-medium", layout === "phone" && "text-body-m")}>
              {rows.length} release{rows.length === 1 ? "" : "s"}
            </span>
            {layout === "desktop" ? (
              <span className="min-w-0 text-muted-foreground">from {formatList(sources)}</span>
            ) : (
              <span className="text-small text-muted-foreground">{ORDER_CAPTION}</span>
            )}
            {replaces ? (
              <p className="w-full text-small text-muted-foreground">{replaces}</p>
            ) : null}
          </div>
          <ul
            aria-label="Releases"
            className={cn(
              "border-border bg-card",
              layout === "desktop" ? "rounded-xl border shadow-card" : "-mx-4 border-y",
            )}
          >
            {layout === "desktop" ? (
              <li
                aria-hidden
                className={cn(
                  DESKTOP_ROW,
                  "min-h-10 py-0 text-caption font-medium text-muted-foreground",
                )}
              >
                <span>Release</span>
                <span>Quality</span>
                <span className="text-right">Size</span>
                <span className="text-right">Seeders</span>
                <span />
              </li>
            ) : null}
            {rows.map((row, index) => (
              <ReleaseItem
                key={row.release_id}
                target={target}
                subject={subject ?? row.title}
                row={row}
                searchedAt={query.dataUpdatedAt}
                layout={layout}
                primary={index === 0 && !row.blocklisted}
                usenet={isUsenetRelease(row, usenetIndexers)}
              />
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}

const DESKTOP_ROW =
  "grid grid-cols-[minmax(0,1fr)_120px_96px_112px_128px] items-center gap-4 border-b border-border px-4 py-3 last:border-b-0";

function ResultsSkeleton() {
  return (
    <div data-testid="release-skeleton" aria-hidden className="flex flex-col gap-3">
      {[0, 1, 2, 3].map((i) => (
        <Skeleton key={i} className="h-16 rounded-lg" />
      ))}
    </div>
  );
}

function FailedIndexers({ failures }: { failures: IndexerFailureView[] }) {
  const one = failures.length === 1;
  return (
    <div
      role="status"
      className="grid grid-cols-[20px_minmax(0,1fr)] gap-3 rounded-xl border border-border bg-card px-4 py-3"
    >
      <TriangleAlert className="size-5 text-status-failed" aria-hidden />
      <div className="min-w-0">
        <p className="text-body font-medium">
          {failures.length} indexer{one ? "" : "s"} didn’t answer, so {one ? "its" : "their"}{" "}
          releases are missing here
        </p>
        <ul className="mt-1 flex flex-col gap-1 text-small text-muted-foreground">
          {failures.map((failure) => (
            <li key={failure.indexer} className="break-words">
              <span className="font-medium text-foreground">{failure.indexer}</span> ·{" "}
              {failure.reason}
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}

function SkippedSources({ skipped }: { skipped: SkippedSourceView[] }) {
  const one = skipped.length === 1;
  return (
    <div
      role="status"
      className="grid grid-cols-[20px_minmax(0,1fr)] gap-3 rounded-xl border border-border bg-card px-4 py-3"
    >
      <TriangleAlert className="size-5 text-status-missing" aria-hidden />
      <div className="min-w-0">
        <p className="text-body font-medium">
          {skipped.length} indexer{one ? "" : "s"} sat out this search, so {one ? "its" : "their"}{" "}
          releases are missing here
        </p>
        <ul className="mt-1 flex flex-col gap-1 text-small text-muted-foreground">
          {skipped.map((source) => (
            <li key={source.indexer} className="break-words">
              <span className="font-medium text-foreground">{source.indexer}</span> ·{" "}
              {skippedReason(source)}
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}

function isUsenetRelease(row: ReleaseView, usenetIndexers: ReadonlySet<string>): boolean {
  return row.indexers.length > 0 && row.indexers.every((name) => usenetIndexers.has(name));
}

function Seeders({ seeders }: { seeders: number | null }) {
  if (seeders === null) {
    return <span className="text-small text-muted-foreground">No seeder count</span>;
  }
  return (
    <>
      <span className={cn("text-subsection", seeders < FEW_SEEDERS && "text-status-missing")}>
        {seeders}
      </span>{" "}
      <span className="text-small text-muted-foreground">seeder{seeders === 1 ? "" : "s"}</span>
    </>
  );
}

function ReleaseTags({ row, usenet }: { row: ReleaseView; usenet: boolean }) {
  return (
    <>
      {usenet ? (
        <Badge variant="secondary" className="px-1.5 py-0 text-[10px]">
          Usenet
        </Badge>
      ) : null}
      {row.pack ? (
        <Badge
          variant="secondary"
          className="gap-1 px-1.5 py-0 text-[10px]"
          title="Pack: a grab downloads only this album's files"
        >
          <Package className="size-3" aria-hidden />
          Pack
        </Badge>
      ) : null}
      {row.blocklisted ? <StatusChip status={BLOCKLISTED} /> : null}
    </>
  );
}

function ReleaseItem({
  target,
  subject,
  row,
  searchedAt,
  layout,
  primary,
  usenet,
}: {
  target: ReleaseTarget;
  subject: string;
  row: ReleaseView;
  searchedAt: number;
  layout: Layout;
  primary: boolean;
  usenet: boolean;
}) {
  const age = row.published_at > 0 ? formatReleaseAge(row.published_at) : null;
  const source = row.indexers.join(", ");
  const quality = row.quality ? releaseTierLabel(row.quality) : null;
  const { grab, done } = useGrab({ target, subject, row, searchedAt });
  const action = (
    <GrabAction
      target={target}
      row={row}
      grab={grab}
      done={done}
      primary={primary}
      layout={layout}
    />
  );
  // The free-text grab's refusal shows in its hint dialog instead; an already-downloading
  // refusal goes with its Grabbed state once the list is searched again.
  const refusal =
    grab.isError && target.kind !== "query" && (done || !isAlreadyDownloading(grab.error)) ? (
      <RowError error={grab.error} fallback="Grab failed." />
    ) : null;

  if (layout === "desktop") {
    return (
      <li className={cn(DESKTOP_ROW, "min-h-16")}>
        <div className="min-w-0">
          <p className="font-mono text-small wrap-anywhere">{row.title}</p>
          <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-small text-muted-foreground">
            {[source, age]
              .filter((part): part is string => Boolean(part))
              .map((part, i) => (
                <span key={part} className="contents">
                  {i > 0 ? <span aria-hidden>·</span> : null}
                  <span>{part}</span>
                </span>
              ))}
            <ReleaseTags row={row} usenet={usenet} />
          </div>
        </div>
        <span>{quality}</span>
        <span className="text-right font-mono tabular-nums">{formatBytes(row.size_bytes)}</span>
        <span className="text-right">
          <Seeders seeders={row.seeders ?? null} />
        </span>
        <span className="text-right">{action}</span>
        {refusal ? <div className="col-span-full -mt-3">{refusal}</div> : null}
      </li>
    );
  }

  return (
    <li className="border-b border-border px-4 py-3 last:border-b-0">
      <p className="font-mono text-small wrap-anywhere">{row.title}</p>
      <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-small text-muted-foreground">
        {quality ? <span className="text-foreground">{quality}</span> : null}
        {quality ? <span aria-hidden>·</span> : null}
        <span className="font-mono">{formatBytes(row.size_bytes)}</span>
        {age ? <span aria-hidden>·</span> : null}
        {age ? <span>{age}</span> : null}
        <ReleaseTags row={row} usenet={usenet} />
      </div>
      <div className="mt-2 flex items-center gap-3">
        <div className="min-w-0 flex-1">
          <Seeders seeders={row.seeders ?? null} />
          {source ? <span className="text-small text-muted-foreground"> · {source}</span> : null}
        </div>
        {action}
      </div>
      {refusal}
    </li>
  );
}

function isAlreadyDownloading(error: unknown): boolean {
  return error instanceof ApiError && error.status === CONFLICT;
}

// A row stays Grabbed until the search answers again after its grab ended, while a grab still
// running and the hint dialog survive any re-read: the row is never remounted for one.
function useGrab({
  target,
  subject,
  row,
  searchedAt,
}: {
  target: ReleaseTarget;
  subject: string;
  row: ReleaseView;
  searchedAt: number;
}) {
  const queryClient = useQueryClient();
  const notifyDownload = useDownloadsNotice();
  const shownAnswer = useRef(searchedAt);
  useEffect(() => {
    shownAnswer.current = searchedAt;
  });
  const [doneFor, setDoneFor] = useState<number | null>(null);
  const grab = useMutation({
    mutationFn: (hint: string) => grabFor(target, row, hint),
    onError: (error) => {
      if (isAlreadyDownloading(error)) {
        setDoneFor(shownAnswer.current);
      }
    },
    onSuccess: () => {
      setDoneFor(shownAnswer.current);
      notifyDownload(`Downloading ${subject}`);
      const library = grabLibrary(target);
      if (library !== null) {
        void invalidateLibrary(queryClient, library);
      }
      // invalidateQueries never rejects; a failed refetch shows in that query's own error state.
      void queryClient.invalidateQueries({ queryKey: queryKeys.queue() });
    },
  });
  return { grab, done: doneFor === searchedAt };
}

function GrabAction({
  target,
  row,
  grab,
  done,
  primary,
  layout,
}: {
  target: ReleaseTarget;
  row: ReleaseView;
  grab: ReturnType<typeof useGrab>["grab"];
  done: boolean;
  primary: boolean;
  layout: Layout;
}) {
  const [queryGrabOpen, setQueryGrabOpen] = useState(false);
  const [hint, setHint] = useState("");
  const idle = row.blocklisted ? "Grab anyway" : "Grab";
  const label = done ? GRABBED : grab.isPending ? GRABBING : idle;

  const handleGrab = () => {
    if (target.kind === "query") {
      setHint("");
      grab.reset();
      setQueryGrabOpen(true);
      return;
    }
    grab.mutate("");
  };

  const handleQueryGrab = () => {
    grab.mutate(hint, {
      onSuccess: () => {
        setQueryGrabOpen(false);
        setHint("");
      },
    });
  };

  return (
    <>
      <Button
        variant={primary ? "default" : "outline"}
        className={cn(
          layout === "desktop" ? DESKTOP_ROW_ACTION : PHONE_ACTION,
          primary && "border border-transparent",
        )}
        onClick={handleGrab}
        disabled={grab.isPending || done}
        aria-label={`${label} ${row.title}`}
      >
        {label}
      </Button>
      {target.kind === "query" ? (
        <Dialog open={queryGrabOpen} onOpenChange={setQueryGrabOpen}>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Grab release</DialogTitle>
              <DialogDescription className="truncate">{row.title}</DialogDescription>
            </DialogHeader>
            <div className="flex flex-col gap-2">
              <Label htmlFor="grab-hint">Target hint (optional)</Label>
              <Input
                id="grab-hint"
                value={hint}
                onChange={(e) => setHint(e.target.value)}
                placeholder="e.g. a library folder or label"
              />
            </div>
            {grab.isError ? (
              <p
                role="alert"
                className="rounded-md bg-status-failed-soft px-3 py-2 text-small text-status-failed"
              >
                {errorMessage(grab.error, "Grab failed.")}
              </p>
            ) : null}
            <DialogFooter>
              <Button
                variant="outline"
                onClick={() => setQueryGrabOpen(false)}
                disabled={grab.isPending}
              >
                Cancel
              </Button>
              <Button onClick={handleQueryGrab} disabled={grab.isPending}>
                {grab.isPending ? GRABBING : "Grab"}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      ) : null}
    </>
  );
}

function grabFor(target: ReleaseTarget, row: ReleaseView, hint: string): Promise<unknown> {
  switch (target.kind) {
    case "movie":
      return api.grabMovie(target.id, {
        ...grabBase(row),
        score_total: row.score.total,
        size_bytes: row.size_bytes,
        // JSON drops an undefined field, and the body names an unreported count as null.
        seeders: row.seeders ?? null,
      });
    case "series":
      return api.grabSeries(target.id, grabBase(row));
    case "season":
      return api.grabSeason(target.seriesId, target.seasonNumber, grabBase(row));
    case "episode":
      return api.grabEpisode(target.seriesId, target.episodeId, grabBase(row));
    case "album": {
      const body: GrabAlbumRequest = { ...grabBase(row), pack: row.pack ?? false };
      return api.grabAlbum(target.artistId, target.albumId, body);
    }
    case "query": {
      const trimmed = hint.trim();
      return api.grab({ ...grabBase(row), target: trimmed ? { hint: trimmed } : null });
    }
    default:
      return unreachable(target, `Unknown release target: ${JSON.stringify(target)}`);
  }
}

function grabBase(row: ReleaseView): GrabSeriesRequest {
  return {
    release_id: row.release_id,
    title: row.title,
    download_url: row.download_url,
    // A grab is labelled with the indexer whose link `download_url` is.
    indexer: row.served_by,
  };
}
