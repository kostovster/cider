import { ChevronLeft } from "lucide-react";

import type { ManualImportFileView, TrackView } from "@/lib/api";
import { isMultiDisc } from "@/lib/musicMeta";
import { cn } from "@/lib/utils";
import type { Layout } from "@/hooks/useLayout";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { DialogFooter } from "@/components/ui/dialog";
import {
  filesText,
  keptFileCount,
  type FillCard,
  type groupFiles,
} from "@/components/blocks/manual-import-schema";
import {
  FillTrackCard,
  GroupHeading,
  KeptGroup,
  UnplacedFile,
} from "@/components/blocks/manual-import-groups";
import { PHONE_COLUMN } from "@/components/blocks/manual-import-steps";

export function BackToDownloads({ onBack, disabled }: { onBack: () => void; disabled: boolean }) {
  return (
    <Button
      type="button"
      variant="ghost"
      onClick={onBack}
      disabled={disabled}
      className={cn(DESKTOP_ROW_ACTION, "sm:mr-auto")}
    >
      <ChevronLeft />
      Downloads
    </Button>
  );
}

/** What the file groups read from and write to the mapping form. */
export interface Mapping {
  readonly trackAt: (position: number) => string;
  readonly setTracks: (changes: readonly (readonly [number, string])[]) => void;
  readonly chosenIn: (card: FillCard) => ManualImportFileView | undefined;
  readonly choose: (card: FillCard, chosen: ManualImportFileView | undefined) => void;
}

export function MappingGroups({
  layout,
  tracks,
  rows,
  groups,
  mapping,
  disabled,
}: {
  layout: Layout;
  tracks: readonly TrackView[];
  rows: readonly ManualImportFileView[];
  groups: ReturnType<typeof groupFiles>;
  mapping: Mapping;
  disabled: boolean;
}) {
  const multiDisc = isMultiDisc(tracks);
  if (rows.length === 0) {
    return (
      <p className="mt-4 text-small text-muted-foreground">This download holds no audio file.</p>
    );
  }
  return (
    <>
      {groups.fills.length > 0 ? (
        <>
          <GroupHeading title="Fills a missing track" count={String(groups.fills.length)} first />
          <div className="flex flex-col gap-3">
            {groups.fills.map((card) => (
              <FillTrackCard
                key={card.track.id}
                card={card}
                layout={layout}
                tracks={tracks}
                multiDisc={multiDisc}
                chosen={mapping.chosenIn(card)}
                disabled={disabled}
                onChoose={(chosen) => mapping.choose(card, chosen)}
              />
            ))}
          </div>
        </>
      ) : null}
      {groups.kept.length > 0 ? (
        <KeptGroup kept={groups.kept} total={keptFileCount(groups.kept)} multiDisc={multiDisc} />
      ) : null}
      {groups.unplaced.length > 0 ? (
        <>
          <GroupHeading title="Not matched" count={filesText(groups.unplaced.length)} />
          <ul className="divide-y divide-border rounded-lg border border-border bg-card">
            {groups.unplaced.map(({ file, position }) => (
              <UnplacedFile
                key={file.index}
                file={file}
                tracks={tracks}
                multiDisc={multiDisc}
                value={mapping.trackAt(position)}
                disabled={disabled}
                onChange={(trackId) => mapping.setTracks([[position, trackId]])}
              />
            ))}
          </ul>
        </>
      ) : null}
    </>
  );
}

export function KeptNote({ kept }: { kept: number }) {
  return (
    <p className="mt-3 text-small text-muted-foreground">
      {kept > 0
        ? `A track that already has a file keeps it; these ${filesText(kept)} are not imported. `
        : null}
      cider never overwrites a file it finds at a track&apos;s place on disk; such a track is
      reported as a conflict after the import.
    </p>
  );
}

export function MappingFooter({
  layout,
  count,
  pending,
  canGoBack,
  onBack,
  onCancel,
}: {
  layout: Layout;
  count: number;
  pending: boolean;
  canGoBack: boolean;
  onBack: () => void;
  onCancel: () => void;
}) {
  const phone = layout === "phone";
  const submit = (
    <Button
      type="submit"
      disabled={pending || count === 0}
      className={phone ? "h-11 w-full text-body-m" : DESKTOP_ROW_ACTION}
    >
      {pending ? "Importing…" : `Import ${filesText(count)}`}
    </Button>
  );
  if (phone) {
    return (
      <div className="shrink-0 border-t border-border bg-sidebar px-4 pt-2 pb-[max(8px,var(--inset-bottom))]">
        <div className={PHONE_COLUMN}>{submit}</div>
      </div>
    );
  }
  return (
    <DialogFooter className="sm:items-center">
      {canGoBack ? <BackToDownloads onBack={onBack} disabled={pending} /> : null}
      <Button
        type="button"
        variant="outline"
        className={DESKTOP_ROW_ACTION}
        disabled={pending}
        onClick={onCancel}
      >
        Cancel
      </Button>
      {submit}
    </DialogFooter>
  );
}
