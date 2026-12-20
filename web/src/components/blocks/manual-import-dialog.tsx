/**
 * ManualImportDialog — imports a music download's files by hand onto one
 * album's tracks: the album's downloads, then the chosen one's files grouped
 * by placement. Below `lg` it is a full-screen task sheet.
 */
import { useRef, useState } from "react";
import { useForm } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { skipToken, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { UseMutationResult, UseQueryResult } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, ApiError, errorMessage, isNotFound } from "@/lib/api";
import type {
  AlbumDetailView,
  ManualImportDownloadView,
  ManualImportFileView,
  ManualImportResultView,
} from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { cn } from "@/lib/utils";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { ErrorState } from "@/components/primitives/error-state";
import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter } from "@/components/ui/dialog";
import { Skeleton } from "@/components/ui/skeleton";
import {
  SKIP_FILE,
  buildManualImportRequest,
  groupFiles,
  importCount,
  importSummary,
  keptFileCount,
  manualImportSchema,
  valuesFromFiles,
  type FillCard,
  type ManualImportValues,
} from "@/components/blocks/manual-import-schema";
import {
  BackToDownloads,
  KeptNote,
  MappingFooter,
  MappingGroups,
} from "@/components/blocks/manual-import-mapping";
import {
  DownloadStep,
  DownloadSummary,
  PHONE_SHEET,
  SheetLead,
  StepBody,
  StepHeader,
} from "@/components/blocks/manual-import-steps";

const CONFLICT = 409;

const NO_DOWNLOAD = -1;

const GONE_TEXT = "This download is no longer on its download client.";

const CHANGED_TEXT =
  "The files in this download changed since they were listed. The list below has been refreshed; check the mapping and import again.";

function isConflict(error: unknown): boolean {
  return error instanceof ApiError && error.status === CONFLICT;
}

function saveErrorText(error: Error | null): string | null {
  if (error === null) {
    return null;
  }
  if (isConflict(error)) {
    return CHANGED_TEXT;
  }
  return isNotFound(error) ? GONE_TEXT : errorMessage(error, "The import failed.");
}

export interface ManualImportDialogProps {
  albumId: number;
  onClose: () => void;
  onCloseAutoFocus?: (e: Event) => void;
}

export function ManualImportDialog({
  albumId,
  onClose,
  onCloseAutoFocus,
}: ManualImportDialogProps) {
  const layout = useLayout();
  const content = useRef<HTMLDivElement>(null);
  const [picked, setPicked] = useState<number | null>(null);
  const [editedListing, setEditedListing] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);
  const { album, downloads, files } = useImportReads(albumId, picked);
  const listing = files.data ? JSON.stringify(valuesFromFiles(files.data)) : null;
  const dirty = listing !== null && editedListing === listing;
  const guard = useGuardedClose({ isDirty: dirty, onClose });
  const width = picked === null ? "sm:max-w-[560px]" : "sm:max-w-[760px]";

  return (
    <>
      <Dialog open onOpenChange={(open) => (importing ? undefined : guard.onOpenChange(open))}>
        <DialogContent
          ref={content}
          scrollBody
          showCloseButton={false}
          data-visual-scope
          className={layout === "phone" ? PHONE_SHEET : cn("pt-5", width)}
          {...(importing ? {} : guard.contentProps)}
          // The drawing opens with no control marked; focus rests on the dialog itself.
          onOpenAutoFocus={(e) => {
            e.preventDefault();
            content.current?.focus();
          }}
          onCloseAutoFocus={onCloseAutoFocus}
        >
          {picked === null ? (
            <DownloadStep
              layout={layout}
              album={album}
              downloads={downloads}
              onPick={setPicked}
              onCancel={guard.requestClose}
            />
          ) : (
            <FilesStep
              key={picked}
              layout={layout}
              albumId={albumId}
              grabId={picked}
              album={album}
              download={downloads.data?.find((download) => download.grab_id === picked)}
              files={files}
              listing={listing}
              dirty={dirty}
              onDirtyChange={(changed) => setEditedListing(changed ? listing : null)}
              onImportingChange={setImporting}
              onBack={() => {
                setEditedListing(null);
                setPicked(null);
              }}
              onDone={onClose}
              onCancel={guard.requestClose}
            />
          )}
        </DialogContent>
      </Dialog>
      {guard.discardDialog}
    </>
  );
}

function useImportReads(albumId: number, picked: number | null) {
  const album = useQuery({
    queryKey: queryKeys.album(albumId),
    queryFn: ({ signal }) => api.getAlbum(albumId, signal),
  });
  const downloads = useQuery({
    queryKey: queryKeys.albumManualImport(albumId),
    queryFn: ({ signal }) => api.manualImportDownloads(albumId, signal),
  });
  const files = useQuery({
    queryKey: queryKeys.albumManualImportFiles(albumId, picked ?? NO_DOWNLOAD),
    queryFn:
      picked === null ? skipToken : ({ signal }) => api.manualImportFiles(albumId, picked, signal),
  });
  return { album, downloads, files };
}

interface FilesStepProps {
  layout: Layout;
  albumId: number;
  grabId: number;
  album: UseQueryResult<AlbumDetailView>;
  download: ManualImportDownloadView | undefined;
  files: UseQueryResult<ManualImportFileView[]>;
  listing: string | null;
  dirty: boolean;
  onDirtyChange: (dirty: boolean) => void;
  onImportingChange: (importing: boolean) => void;
  onBack: () => void;
  onDone: () => void;
  onCancel: () => void;
}

interface ImportRequest {
  readonly values: ManualImportValues;
  readonly artistId: number;
}

type ImportMutation = UseMutationResult<ManualImportResultView[], Error, ImportRequest>;

function FilesStep(props: FilesStepProps) {
  const { files, album, listing } = props;
  const save = useImport(props);
  if (files.data && album.data) {
    return (
      <MappingForm key={listing} {...props} albumView={album.data} rows={files.data} save={save} />
    );
  }
  return <FilesPending {...props} />;
}

// A failed import refreshes as a successful one does (files may have landed before the
// failure), and the error shows only once the listing is back: the mutation awaits it.
function useImport({
  albumId,
  grabId,
  onImportingChange,
  onDirtyChange,
  onDone,
}: FilesStepProps): ImportMutation {
  const queryClient = useQueryClient();
  const refresh = (artistId: number) =>
    Promise.all(
      [
        queryKeys.artist(artistId),
        queryKeys.album(albumId),
        queryKeys.albumFiles(albumId),
        queryKeys.albumAcquisition(albumId),
        queryKeys.albumManualImport(albumId),
        queryKeys.albumManualImportFiles(albumId, grabId),
        queryKeys.downloads(),
        queryKeys.activityAll(),
      ].map((queryKey) => queryClient.invalidateQueries({ queryKey })),
    );
  return useMutation({
    mutationFn: ({ values }: ImportRequest) =>
      api.manualImport(albumId, grabId, buildManualImportRequest(values)),
    onMutate: () => onImportingChange(true),
    onSettled: () => onImportingChange(false),
    onError: (_error, { artistId }) => refresh(artistId),
    onSuccess: (results, { artistId }) => {
      toast.success(importSummary(results));
      // refresh only invalidates, so it never rejects; a failed refetch shows in that query's error state.
      void refresh(artistId);
      onDirtyChange(false);
      onDone();
    },
  });
}

function FilesPending({ layout, album, files, onBack, onCancel }: FilesStepProps) {
  return (
    <>
      <StepHeader
        layout={layout}
        album={album.data}
        title="Map files to tracks"
        lead={
          <SheetLead onClick={onBack} back>
            Back
          </SheetLead>
        }
      />
      <StepBody layout={layout}>
        <PendingBody album={album} files={files} />
      </StepBody>
      {layout === "phone" ? null : (
        <DialogFooter>
          <BackToDownloads onBack={onBack} disabled={false} />
          <Button type="button" variant="outline" className={DESKTOP_ROW_ACTION} onClick={onCancel}>
            Cancel
          </Button>
        </DialogFooter>
      )}
    </>
  );
}

function PendingBody({
  album,
  files,
}: {
  album: UseQueryResult<AlbumDetailView>;
  files: UseQueryResult<ManualImportFileView[]>;
}) {
  if (files.error && isNotFound(files.error)) {
    return (
      <p role="alert" className="text-small text-muted-foreground">
        {GONE_TEXT}
      </p>
    );
  }
  const failed = files.error ?? album.error;
  if (failed) {
    const what = files.error ? "list the files" : "load the album";
    return (
      <ErrorState
        title={`Couldn't ${what}`}
        message={errorMessage(failed, `Failed to ${what}.`)}
        // refetch never rejects; a failure renders this error state again.
        onRetry={() => void (files.error ? files.refetch() : album.refetch())}
      />
    );
  }
  return <Skeleton className="h-24" />;
}
function useMappingForm(
  rows: readonly ManualImportFileView[],
  onDirtyChange: (dirty: boolean) => void,
) {
  const [defaults] = useState(() => valuesFromFiles(rows));
  const form = useForm<ManualImportValues>({
    resolver: zodResolver(manualImportSchema),
    defaultValues: defaults,
  });
  const values = form.watch("files");
  const trackAt = (position: number) => form.watch(`files.${position}.trackId`);
  const setTracks = (changes: readonly (readonly [number, string])[]) => {
    for (const [position, trackId] of changes) {
      form.setValue(`files.${position}.trackId`, trackId, {
        shouldDirty: true,
        shouldValidate: form.formState.isSubmitted,
      });
    }
    onDirtyChange(
      form.getValues("files").some((value, at) => value.trackId !== defaults.files[at]?.trackId),
    );
  };
  const chosenIn = (card: FillCard) =>
    card.files.find(({ position }) => trackAt(position) === String(card.track.id))?.file;
  const choose = (card: FillCard, chosen: ManualImportFileView | undefined) =>
    setTracks(
      card.files.map(({ file, position }) => [
        position,
        file === chosen ? String(card.track.id) : SKIP_FILE,
      ]),
    );
  return { form, count: importCount({ files: values }), trackAt, setTracks, chosenIn, choose };
}

function MappingForm({
  layout,
  albumView,
  download,
  rows,
  save,
  dirty,
  onDirtyChange,
  onBack,
  onCancel,
}: FilesStepProps & {
  albumView: AlbumDetailView;
  rows: ManualImportFileView[];
  save: ImportMutation;
}) {
  const mapping = useMappingForm(rows, onDirtyChange);
  const { form, count } = mapping;
  const groups = groupFiles(rows, albumView.tracks);
  const conflict = isConflict(save.error);
  const canGoBack = !dirty || conflict;
  const formError =
    form.formState.errors.files?.message ?? form.formState.errors.files?.root?.message;
  const submit = (values: ManualImportValues) =>
    save.mutate({ values, artistId: albumView.artist_id });

  return (
    <form
      noValidate
      className={layout === "phone" ? "gap-0" : "gap-4"}
      onSubmit={form.handleSubmit(submit)}
    >
      <StepHeader
        layout={layout}
        album={albumView}
        title="Map files to tracks"
        lead={
          <SheetLead
            onClick={canGoBack ? onBack : onCancel}
            back={canGoBack}
            disabled={save.isPending}
          >
            {canGoBack ? "Back" : "Cancel"}
          </SheetLead>
        }
      />
      <StepBody layout={layout}>
        {download === undefined ? null : (
          <DownloadSummary
            layout={layout}
            download={download}
            files={rows.length}
            toFill={groups.fills.length}
          />
        )}
        <MappingGroups
          layout={layout}
          tracks={albumView.tracks}
          rows={rows}
          groups={groups}
          mapping={mapping}
          disabled={save.isPending}
        />
        {[formError, saveErrorText(save.error)].map((message) =>
          message ? (
            <p key={message} role="alert" className="mt-3 text-sm text-destructive">
              {message}
            </p>
          ) : null,
        )}
        <KeptNote kept={keptFileCount(groups.kept)} />
      </StepBody>
      <MappingFooter
        layout={layout}
        count={count}
        pending={save.isPending}
        canGoBack={canGoBack}
        onBack={onBack}
        onCancel={onCancel}
      />
    </form>
  );
}
