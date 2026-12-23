import type { ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { CircleX, FileAudio, FileVideo, LoaderCircle, Search } from "lucide-react";
import { RadioGroup } from "radix-ui";

import { api, errorMessage } from "@/lib/api";
import type { ReviewFileView, ReviewItemView } from "@/lib/api";
import type { Layout } from "@/hooks/useLayout";
import { formatBytes, formatCountOf, formatUnixDayTime, unixToIso } from "@/lib/format";
import { releaseTypeSingularLabel } from "@/lib/musicMeta";
import { queryKeys } from "@/lib/queryKeys";
import {
  candidateKind,
  causeGroups,
  causeLine,
  folderArtist,
  folderName,
  matchPercent,
  tagsLine,
  whyLine,
  type ReviewCandidate,
  type UnrecordedCause,
} from "@/lib/scanReview";
import { REFUSED } from "@/lib/status/scan";
import { cn } from "@/lib/utils";
import { DESKTOP_BUTTON } from "@/routes/admin/library/review-classes";
import { PHONE_BLEED } from "@/routes/admin/shell/gutter";
import { Artwork } from "@/components/primitives/artwork";
import { ErrorState } from "@/components/primitives/error-state";
import { kindThumb } from "@/components/primitives/kind-thumb";
import { PageTitle } from "@/components/primitives/page-title";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";

const MONO = "font-mono text-small";
// Desktop sets a block on the page's own background; the phone draws it as a card.
const BLOCK_FILL = { desktop: "bg-background shadow-card", phone: "bg-card" } as const;

function folderMeta(item: ReviewItemView): string {
  const { file_count: count, size_bytes: size, formats } = item.folder;
  const files = formatCountOf(count, { one: "file", many: "files" });
  return count === 0 ? files : [files, formatBytes(size), formats.join(", ")].join(" · ");
}

/** A review row's folder: its artist, name, file count, size, formats and path. */
export function FolderSummary({ item, layout }: { item: ReviewItemView; layout: Layout }) {
  const artist = folderArtist(item);
  const name = folderName(item);
  return (
    <div>
      {artist ? <p className="text-small text-muted-foreground">{artist}</p> : null}
      {layout === "phone" ? (
        <PageTitle tab="Scan review" className="text-section wrap-anywhere">
          {name}
        </PageTitle>
      ) : (
        <h2 className="text-section wrap-anywhere">{name}</h2>
      )}
      <p className="mt-1 text-small text-muted-foreground">{folderMeta(item)}</p>
      <p className={cn(MONO, "mt-1 wrap-anywhere text-muted-foreground")}>{item.path}</p>
    </div>
  );
}

/** What the refusal panel shows: a kept or live refused decision, or one still running. */
export interface ShownRefusal {
  readonly kind: "adopt" | "skip" | "running";
  readonly summary: string;
  readonly refusedAt: number | null;
}

const REFUSAL_HEADINGS = {
  adopt: "Adopt refused",
  skip: "Skip refused",
  running: "Still running",
} as const satisfies Record<ShownRefusal["kind"], string>;

/** A refused decision on the row, with its time and the way on: Search another title. */
export function RefusalPanel({
  refusal,
  layout,
  onSearch,
}: {
  refusal: ShownRefusal;
  layout: Layout;
  onSearch: (() => void) | null;
}) {
  const heading = REFUSAL_HEADINGS[refusal.kind];
  const running = refusal.kind === "running";
  const Icon = running ? LoaderCircle : CircleX;
  return (
    <section
      aria-label={heading}
      className={cn(
        "mt-4 rounded-xl border p-4",
        running ? "border-border bg-muted" : "border-status-failed-dot bg-status-failed-soft",
      )}
    >
      <div
        className={cn(
          "flex items-center gap-2 text-body font-semibold",
          running ? "text-foreground" : "text-status-failed",
        )}
      >
        <Icon className="size-4.5 shrink-0" aria-hidden />
        <span>{heading}</span>
        {refusal.refusedAt !== null ? (
          <time
            dateTime={unixToIso(refusal.refusedAt)}
            className="ml-auto text-small font-normal text-muted-on-fill"
          >
            {formatUnixDayTime(refusal.refusedAt)}
          </time>
        ) : null}
      </div>
      <p
        className={cn(
          "mt-1 wrap-anywhere text-foreground",
          layout === "phone" ? "text-body-m" : "text-body",
        )}
      >
        {refusal.summary}
      </p>
      {onSearch ? (
        <div className="mt-3 flex flex-wrap gap-2">
          <Button
            variant="outline"
            onClick={onSearch}
            className={layout === "phone" ? "h-11 px-4 text-body-m" : DESKTOP_BUTTON}
          >
            <Search aria-hidden />
            Search another title
          </Button>
        </div>
      ) : null}
    </section>
  );
}

function BlockHeading({ title, count, layout }: { title: string; count: number; layout: Layout }) {
  const Tag = layout === "phone" ? "h2" : "h3";
  return (
    <div className="mt-6 mb-2 flex items-baseline gap-2 text-body">
      <Tag className={layout === "phone" ? "text-subsection" : "text-body font-semibold"}>
        {title}
      </Tag>
      <span className="text-muted-foreground">{count}</span>
    </div>
  );
}

function FileRow({
  file,
  item,
  showCause,
}: {
  file: ReviewFileView;
  item: ReviewItemView;
  showCause: boolean;
}) {
  const Icon = item.media_type === "music" ? FileAudio : FileVideo;
  // A refused file shows its cause in place of its tags, or on the phone under its cause's heading.
  const detail = file.refusal !== null ? null : tagsLine(file.tags, folderArtist(item));
  return (
    <li className="grid grid-cols-[16px_1fr_auto] items-start gap-3 px-4 py-2.5">
      <Icon className="mt-0.5 size-4 text-muted-foreground" aria-hidden />
      <div className="min-w-0">
        <p className={cn(MONO, "wrap-anywhere")}>{file.name}</p>
        {file.refusal !== null && showCause ? (
          <p className="text-small text-status-failed">{causeLine(file.refusal)}</p>
        ) : null}
        {detail !== null ? <p className="text-small text-muted-foreground">{detail}</p> : null}
      </div>
      <span className={cn(MONO, "text-muted-foreground")}>{formatBytes(file.size_bytes)}</span>
    </li>
  );
}

function CauseHeading({ cause, count }: { cause: UnrecordedCause; count: number }) {
  return (
    <li className="flex items-start gap-2 px-4 pt-3 pb-2 text-body font-medium text-status-failed">
      <CircleX className="mt-0.5 size-4 shrink-0" aria-hidden />
      <span>{causeLine(cause)}</span>
      <span className="ml-auto text-muted-foreground">{count}</span>
    </li>
  );
}

function FileRows({
  files,
  item,
  layout,
}: {
  files: readonly ReviewFileView[];
  item: ReviewItemView;
  layout: Layout;
}) {
  if (layout === "desktop") {
    return files.map((file) => <FileRow key={file.name} file={file} item={item} showCause />);
  }
  const groups = causeGroups(files, (file) => file.refusal);
  const rest = files.filter((file) => file.refusal === null);
  return (
    <>
      {groups.map(({ cause, items }) => [
        <CauseHeading key={`cause:${cause}`} cause={cause} count={items.length} />,
        ...items.map((file) => (
          <FileRow key={file.name} file={file} item={item} showCause={false} />
        )),
      ])}
      {rest.map((file) => (
        <FileRow key={file.name} file={file} item={item} showCause={false} />
      ))}
    </>
  );
}

/** The files of a row's folder, each with the tags read or the cause a refusal named. */
export function FileList({ item, layout }: { item: ReviewItemView; layout: Layout }) {
  const files = useQuery({
    queryKey: queryKeys.scanReviewFiles(item.id),
    queryFn: ({ signal }) => api.listScanReviewFiles(item.id, signal),
  });
  const box = cn(
    "divide-y divide-border overflow-hidden border border-border",
    BLOCK_FILL[layout],
    layout === "phone" ? cn(PHONE_BLEED, "border-x-0") : "rounded-lg",
  );

  let body: ReactNode;
  if (files.isPending) {
    body = (
      <div className={cn(box, "flex flex-col gap-2 p-4")} aria-busy>
        <Skeleton className="h-4 w-3/4" />
        <Skeleton className="h-4 w-1/2" />
      </div>
    );
  } else if (files.isError) {
    body = (
      <ErrorState
        title="The files could not be read"
        message={errorMessage(files.error, "The folder's files could not be listed.")}
        onRetry={() => void files.refetch()}
        className="py-6"
      />
    );
  } else {
    const { files: listed, more } = files.data;
    body = (
      <ul aria-label="Files" className={box}>
        <FileRows files={listed} item={item} layout={layout} />
        {more > 0 ? (
          <li className="px-4 py-2.5 text-small text-muted-foreground">
            {formatCountOf(more, { one: "more file", many: "more files" })}
          </li>
        ) : null}
      </ul>
    );
  }

  return (
    <section aria-label="Files">
      <BlockHeading title="Files" count={item.folder.file_count} layout={layout} />
      {body}
    </section>
  );
}

function CandidateArt({ candidate, item }: { candidate: ReviewCandidate; item: ReviewItemView }) {
  return (
    <Artwork
      thumb={kindThumb(candidateKind(item), candidate.poster_url)}
      size="w185"
      lazy
      className="size-12 shrink-0 rounded-md bg-secondary"
      glyphClassName="size-5"
    />
  );
}

function candidateMeta(candidate: ReviewCandidate, layout: Layout): string {
  return [
    layout === "desktop" ? candidate.artist : null,
    candidate.year === null ? null : String(candidate.year),
    candidate.release_type === null ? null : releaseTypeSingularLabel(candidate.release_type),
  ]
    .filter((part) => part !== null && part !== "")
    .join(" · ");
}

function CandidateRow({
  candidate,
  item,
  layout,
  refused,
}: {
  candidate: ReviewCandidate;
  item: ReviewItemView;
  layout: Layout;
  refused: boolean;
}) {
  const why = layout === "desktop" ? whyLine(candidate.why) : null;
  const meta = candidateMeta(candidate, layout);
  return (
    <RadioGroup.Item
      value={candidate.id}
      className="group grid min-h-18 w-full grid-cols-[20px_48px_1fr_auto] items-center gap-3 rounded-xl px-4 py-3 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring data-[state=checked]:shadow-[inset_0_0_0_1px_var(--color-link)]"
    >
      <span
        aria-hidden
        className="size-5 rounded-full border-[1.5px] border-input group-data-[state=checked]:border-6 group-data-[state=checked]:border-link"
      />
      <CandidateArt candidate={candidate} item={item} />
      <span className="min-w-0">
        <span
          className={cn(
            "flex flex-wrap items-center gap-x-2 gap-y-1 font-medium",
            layout === "phone" ? "text-body-m" : "text-body",
          )}
        >
          {candidate.title}
          {refused ? <StatusChip status={REFUSED} /> : null}
        </span>
        {meta !== "" ? (
          <span className="block text-small text-muted-foreground">{meta}</span>
        ) : null}
        {why !== null ? (
          <span className="block text-small text-muted-foreground">{why}</span>
        ) : null}
      </span>
      <span className="text-right">
        <span className="block font-mono text-body font-medium tabular-nums">
          {matchPercent(candidate.score)}
        </span>
        <span className="block text-caption text-muted-foreground">match</span>
      </span>
    </RadioGroup.Item>
  );
}

/** The ranked candidates as radio rows, the refused one marked, then `footer`. */
export function CandidateList({
  item,
  layout,
  selectedId,
  refusedId,
  onSelect,
  footer,
}: {
  item: ReviewItemView;
  layout: Layout;
  selectedId: string | null;
  refusedId: string | null;
  onSelect: (id: string) => void;
  footer: ReactNode;
}) {
  return (
    <section aria-label="Candidates">
      <BlockHeading title="Candidates" count={item.candidates.length} layout={layout} />
      <div className={cn("overflow-hidden rounded-xl border border-border", BLOCK_FILL[layout])}>
        {item.candidates.length > 0 ? (
          <RadioGroup.Root
            aria-label="Candidates"
            value={selectedId ?? ""}
            onValueChange={onSelect}
            className="flex flex-col"
          >
            {item.candidates.map((candidate) => (
              <CandidateRow
                key={candidate.id}
                candidate={candidate}
                item={item}
                layout={layout}
                refused={candidate.id === refusedId}
              />
            ))}
          </RadioGroup.Root>
        ) : (
          <p className="px-4 py-3 text-small text-muted-foreground">
            Nothing the search returned scored high enough.
          </p>
        )}
        <div className="border-t border-border">{footer}</div>
      </div>
    </section>
  );
}
