import type { ReactNode } from "react";
import type { UseQueryResult } from "@tanstack/react-query";
import { ChevronLeft, ChevronRight, Folder } from "lucide-react";

import { errorMessage } from "@/lib/api";
import type { AlbumDetailView, ManualImportDownloadView } from "@/lib/api";
import { formatBytes, formatUnixDayMonth } from "@/lib/format";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { ErrorState } from "@/components/primitives/error-state";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import {
  DialogBody,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import { albumContext, filesText, toFillText } from "@/components/blocks/manual-import-schema";

export const PHONE_SHEET =
  "top-0 left-0 h-dvh max-h-none w-full max-w-none translate-x-0 translate-y-0 gap-0 rounded-none border-0 bg-background p-0 pr-(--inset-right) pl-(--inset-left) shadow-none sm:max-w-none";

export const PHONE_COLUMN = "mx-auto w-full max-w-3xl";

export function StepHeader({
  layout,
  album,
  title,
  lead,
}: {
  layout: Layout;
  album: AlbumDetailView | undefined;
  title: string;
  lead: ReactNode;
}) {
  const context = albumContext(album);
  if (layout === "phone") {
    return (
      <div className="mt-1 grid h-13 shrink-0 grid-cols-[88px_minmax(0,1fr)_88px] items-center border-b border-border px-1">
        <div className="flex">{lead}</div>
        <DialogTitle className="text-center text-body-m font-semibold">{title}</DialogTitle>
        <DialogDescription className="sr-only">{context}</DialogDescription>
      </div>
    );
  }
  return (
    <DialogHeader chrome={false} className="gap-0 text-left sm:text-left">
      <DialogDescription className="text-small">{context}</DialogDescription>
      <DialogTitle className="text-subsection">{title}</DialogTitle>
    </DialogHeader>
  );
}

export function SheetLead({
  onClick,
  back,
  disabled,
  children,
}: {
  onClick: () => void;
  back?: boolean;
  disabled?: boolean;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      className="flex h-11 items-center gap-1 rounded-md px-3 text-body-m font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50"
    >
      {back ? <ChevronLeft className="size-5" aria-hidden /> : null}
      {children}
    </button>
  );
}

export function StepBody({ layout, children }: { layout: Layout; children: ReactNode }) {
  return layout === "phone" ? (
    <div className="min-h-0 flex-1 overflow-y-auto px-4 pt-4 pb-6">
      <div className={PHONE_COLUMN}>{children}</div>
    </div>
  ) : (
    <DialogBody>{children}</DialogBody>
  );
}

export function DownloadStep({
  layout,
  album,
  downloads,
  onPick,
  onCancel,
}: {
  layout: Layout;
  album: UseQueryResult<AlbumDetailView>;
  downloads: UseQueryResult<ManualImportDownloadView[]>;
  onPick: (grabId: number) => void;
  onCancel: () => void;
}) {
  const phone = layout === "phone";
  return (
    <>
      <StepHeader
        layout={layout}
        album={album.data}
        title="Import files by hand"
        lead={<SheetLead onClick={onCancel}>Cancel</SheetLead>}
      />
      <StepBody layout={layout}>
        {album.data ? <DownloadIntro album={album.data} layout={layout} /> : null}
        <DownloadList layout={layout} downloads={downloads} onPick={onPick} />
        <p className="mt-3 text-small text-muted-foreground">
          Only downloads cider grabbed for this album are listed. Files are never moved out of the
          download until you import them.
        </p>
      </StepBody>
      {phone ? null : (
        <DialogFooter>
          <Button type="button" variant="outline" className={DESKTOP_ROW_ACTION} onClick={onCancel}>
            Cancel
          </Button>
        </DialogFooter>
      )}
    </>
  );
}

function DownloadIntro({ album, layout }: { album: AlbumDetailView; layout: Layout }) {
  const phone = layout === "phone";
  return (
    <>
      {phone ? (
        <>
          <p className="text-small text-muted-foreground">{album.artist_name}</p>
          <p className="mb-3 text-section">{album.album.title}</p>
        </>
      ) : null}
      <p className={cn("text-muted-foreground", phone ? "text-body-m" : "text-body")}>
        Downloads an album grab brought for {album.album.title}. Pick one to map its files onto the
        album&apos;s tracks.
      </p>
    </>
  );
}

function DownloadList({
  layout,
  downloads,
  onPick,
}: {
  layout: Layout;
  downloads: UseQueryResult<ManualImportDownloadView[]>;
  onPick: (grabId: number) => void;
}) {
  if (downloads.error) {
    return (
      <ErrorState
        title="Couldn't list the downloads"
        message={errorMessage(downloads.error, "Failed to load the downloads.")}
        // refetch never rejects; a failure renders this error state again.
        onRetry={() => void downloads.refetch()}
      />
    );
  }
  if (!downloads.data) {
    return <Skeleton className="mt-4 h-16" />;
  }
  if (downloads.data.length === 0) {
    return (
      <p className="mt-4 text-small text-muted-foreground">
        No download of this album is on a download client right now. Cider removes a download it
        refused as soon as it gives up on it.
      </p>
    );
  }
  return (
    <ul className="mt-4 divide-y divide-border overflow-hidden rounded-lg border border-border bg-card">
      {downloads.data.map((download) => (
        <li key={download.grab_id}>
          <DownloadRow download={download} layout={layout} onPick={onPick} />
        </li>
      ))}
    </ul>
  );
}

function DownloadRow({
  download,
  layout,
  onPick,
}: {
  download: ManualImportDownloadView;
  layout: Layout;
  onPick: (grabId: number) => void;
}) {
  return (
    <button
      type="button"
      onClick={() => onPick(download.grab_id)}
      className="grid min-h-16 w-full grid-cols-[36px_minmax(0,1fr)_auto] items-center gap-3 px-4 py-3 text-left transition-colors hover:bg-secondary/50 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
    >
      <span
        aria-hidden
        className="grid size-9 place-items-center rounded-md bg-secondary text-foreground"
      >
        <Folder className="size-4.5" />
      </span>
      <span className="min-w-0">
        <span
          className={cn(
            "block font-mono font-medium wrap-anywhere",
            layout === "phone" ? "text-[0.9375rem] leading-6" : "text-body",
          )}
        >
          {download.release_title}
        </span>
        <DownloadMeta download={download} />
      </span>
      <ChevronRight className="size-6 text-muted-foreground" aria-hidden />
    </button>
  );
}

function DownloadMeta({ download }: { download: ManualImportDownloadView }) {
  return (
    <>
      <span className="block text-small text-muted-foreground">
        {download.client} · {filesText(download.file_count)} · {formatBytes(download.size_bytes)}
      </span>
      <span className="block text-small text-muted-foreground">
        Grabbed {formatUnixDayMonth(download.grabbed_at)}
      </span>
    </>
  );
}

export function DownloadSummary({
  layout,
  download,
  files,
  toFill,
}: {
  layout: Layout;
  download: ManualImportDownloadView;
  files: number;
  toFill: number;
}) {
  return (
    <div className="flex items-start justify-between gap-4">
      <div className="min-w-0">
        <p className="font-mono text-body font-medium wrap-anywhere">{download.release_title}</p>
        <p className="text-small text-muted-foreground">
          {download.client} · {filesText(files)}
        </p>
      </div>
      {layout === "desktop" ? (
        <p className="shrink-0 pt-2 text-small text-muted-foreground">
          {toFillText(files, toFill)}
        </p>
      ) : null}
    </div>
  );
}
