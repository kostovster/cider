import { useState, type ReactNode } from "react";
import { TriangleAlert } from "lucide-react";

import type { ManualImportFileView, TrackView } from "@/lib/api";
import { formatBytes, formatDuration } from "@/lib/format";
import { trackNumber } from "@/lib/musicMeta";
import { TONE_TEXT } from "@/lib/status/chip";
import { KEEPS_ITS_FILE } from "@/lib/status/library";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { StatusChip } from "@/components/primitives/status-chip";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  SKIP_FILE,
  filesText,
  keptRuns,
  matchedByText,
  refusalText,
  runFilesText,
  runNumbers,
  runTitles,
  taggedElsewhereText,
  trackLabel,
  type FillCard,
  type KeptTrack,
} from "@/components/blocks/manual-import-schema";

const LEAVE_EMPTY = "leave";

export function GroupHeading({
  title,
  count,
  first = false,
  action,
}: {
  title: string;
  count: string;
  first?: boolean;
  action?: ReactNode;
}) {
  return (
    <div
      className={cn(
        "mb-2 flex min-h-6 items-center justify-between gap-4",
        first ? "mt-5" : "mt-6",
      )}
    >
      <h3 className="text-small font-semibold text-muted-foreground">
        {title}
        <span className="font-medium"> · {count}</span>
      </h3>
      {action}
    </div>
  );
}

export function FillTrackCard({
  card,
  layout,
  tracks,
  multiDisc,
  chosen,
  disabled,
  onChoose,
}: {
  card: FillCard;
  layout: Layout;
  tracks: readonly TrackView[];
  multiDisc: boolean;
  chosen: ManualImportFileView | undefined;
  disabled: boolean;
  onChoose: (file: ManualImportFileView | undefined) => void;
}) {
  const { track, files } = card;
  const number = trackNumber(track, multiDisc);
  const several = files.length > 1;
  const pick = (value: string) =>
    onChoose(files.find(({ file }) => String(file.index) === value)?.file);
  return (
    <section
      aria-label={`Track ${number}, ${track.title}`}
      className="overflow-hidden rounded-lg border border-border bg-card"
    >
      <TrackCardHeader card={card} number={number} tracks={tracks} multiDisc={multiDisc} />
      {several ? (
        <p className={cn("flex gap-2 px-4 pt-2 text-small", TONE_TEXT.missing)}>
          <TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden />
          <span>{files.length} files match this track. One is imported; pick which.</span>
        </p>
      ) : null}
      <RadioGroup
        aria-label={`File for track ${number}`}
        value={chosen === undefined ? LEAVE_EMPTY : String(chosen.index)}
        onValueChange={pick}
        disabled={disabled}
        className="gap-0"
      >
        {files.map(({ file }) => (
          <FileChoice key={file.index} value={String(file.index)}>
            <span className="font-mono text-small wrap-anywhere">{file.name}</span>
            <span className="font-mono text-small whitespace-nowrap text-muted-foreground">
              {formatBytes(file.size_bytes)}
            </span>
          </FileChoice>
        ))}
        <FileChoice value={LEAVE_EMPTY}>
          <span
            className={cn(
              "text-muted-foreground",
              layout === "phone" ? "text-body-m" : "text-body",
            )}
          >
            Leave track {number} empty
          </span>
        </FileChoice>
      </RadioGroup>
    </section>
  );
}

function TrackCardHeader({
  card,
  number,
  tracks,
  multiDisc,
}: {
  card: FillCard;
  number: string;
  tracks: readonly TrackView[];
  multiDisc: boolean;
}) {
  const { track, files, by } = card;
  const first = files[0];
  const evidence = first ? taggedElsewhereText(first.file, track, tracks, multiDisc) : null;
  return (
    <div className="grid min-h-16 grid-cols-[40px_minmax(0,1fr)] items-center gap-3 border-b border-border px-4 py-3">
      <span className="text-small text-muted-foreground tabular-nums">{number}</span>
      <div className="min-w-0">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
          <span className="text-body font-medium">{track.title}</span>
          {track.duration_ms != null ? (
            <span className="font-mono text-small text-muted-foreground">
              {formatDuration(track.duration_ms)}
            </span>
          ) : null}
          {by === null ? null : (
            <span className="inline-flex h-5 items-center rounded-[4px] bg-secondary px-1.5 text-caption font-medium whitespace-nowrap text-foreground">
              {matchedByText(by)}
            </span>
          )}
        </div>
        {evidence ? <p className="text-small text-muted-foreground">{evidence}</p> : null}
      </div>
    </div>
  );
}

function FileChoice({ value, children }: { value: string; children: ReactNode }) {
  return (
    <RadioGroupItem
      value={value}
      className="grid min-h-13 w-full grid-cols-[20px_minmax(0,1fr)_auto] rounded-none border-t border-border px-4 py-2.5 first-of-type:border-t-0 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
    >
      {children}
    </RadioGroupItem>
  );
}

export function KeptGroup({
  kept,
  total,
  multiDisc,
}: {
  kept: readonly KeptTrack[];
  total: number;
  multiDisc: boolean;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <GroupHeading
        title="Already have a file"
        count={filesText(total)}
        action={
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen((shown) => !shown)}
            className="-my-2.5 inline-flex min-h-11 items-center rounded-md text-small font-medium text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
          >
            {open ? "Hide files" : "Show files"}
          </button>
        }
      />
      <ul className="divide-y divide-border rounded-lg border border-border bg-card">
        {open ? (
          <KeptFiles kept={kept} multiDisc={multiDisc} />
        ) : (
          <KeptRuns kept={kept} multiDisc={multiDisc} />
        )}
      </ul>
    </>
  );
}

const KEPT_ROW =
  "grid min-h-11 grid-cols-[minmax(40px,auto)_minmax(0,1fr)_auto] items-center gap-3 px-4 py-2 text-small";

function KeptRuns({ kept, multiDisc }: { kept: readonly KeptTrack[]; multiDisc: boolean }) {
  return keptRuns(kept).map((run) => (
    <li key={run.first.id} className={KEPT_ROW}>
      <span className="whitespace-nowrap text-muted-foreground tabular-nums">
        {runNumbers(run, multiDisc)}
      </span>
      <span className="min-w-0">
        {runTitles(run)}
        <span className="text-muted-foreground"> · {runFilesText(run)}</span>
      </span>
      <StatusChip status={KEEPS_ITS_FILE} variant="line" className="text-small" />
    </li>
  ));
}

function KeptFiles({ kept, multiDisc }: { kept: readonly KeptTrack[]; multiDisc: boolean }) {
  return kept.flatMap(({ track, files }) =>
    files.map((file) => (
      <li key={file.index} className={KEPT_ROW}>
        <span className="text-muted-foreground tabular-nums">{trackNumber(track, multiDisc)}</span>
        <span className="min-w-0 font-mono wrap-anywhere">{file.name}</span>
        <span className="font-mono whitespace-nowrap text-muted-foreground">
          {formatBytes(file.size_bytes)}
        </span>
      </li>
    )),
  );
}

export function UnplacedFile({
  file,
  tracks,
  multiDisc,
  value,
  disabled,
  onChange,
}: {
  file: ManualImportFileView;
  tracks: readonly TrackView[];
  multiDisc: boolean;
  value: string;
  disabled: boolean;
  onChange: (trackId: string) => void;
}) {
  const id = `manual-import-file-${file.index}`;
  return (
    <li className="flex flex-col gap-1.5 px-4 py-3">
      <label htmlFor={id} className="font-mono text-small wrap-anywhere">
        {file.name}
      </label>
      <span className="text-small text-muted-foreground">
        {file.title === null ? "No title tag" : `Title tag “${file.title}”`} ·{" "}
        {formatBytes(file.size_bytes)}
      </span>
      {file.placement.kind === "unplaced" ? (
        <span className="text-small text-muted-foreground">
          {refusalText(file.placement.reason)}
        </span>
      ) : null}
      <TrackPicker
        id={id}
        tracks={tracks}
        multiDisc={multiDisc}
        value={value}
        disabled={disabled}
        onChange={onChange}
      />
    </li>
  );
}

function TrackPicker({
  id,
  tracks,
  multiDisc,
  value,
  disabled,
  onChange,
}: {
  id: string;
  tracks: readonly TrackView[];
  multiDisc: boolean;
  value: string;
  disabled: boolean;
  onChange: (trackId: string) => void;
}) {
  return (
    <Select value={value} onValueChange={onChange} disabled={disabled}>
      <SelectTrigger id={id} className="w-full">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value={SKIP_FILE}>Don&apos;t import</SelectItem>
        {tracks.map((track) => (
          <SelectItem key={track.id} value={String(track.id)}>
            {trackLabel(track, multiDisc)}
            {track.has_file ? " (has a file)" : ""}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}
