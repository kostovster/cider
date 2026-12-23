import { useState, type ReactNode } from "react";
import { Navigate, useParams } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { Trash2 } from "lucide-react";

import type { RootFolderView } from "@/lib/api";
import { formatBytes } from "@/lib/format";
import { MEDIA } from "@/lib/libraryMedia";
import { queries } from "@/lib/queries";
import { settingsHref, settingsSection } from "@/lib/settingsSections";
import { hardlinkChip, rootStateChip } from "@/lib/status/connections";
import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { QueryBand } from "@/components/blocks/query-band";
import { SETTINGS_CARD } from "@/components/blocks/settings-row";
import { PageHeader } from "@/components/primitives/page-header";
import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import {
  useAcceptCopies,
  useDeleteRootFolder,
} from "@/routes/admin/settings/root-folders/root-actions";
import {
  checkedText,
  clientReason,
  copies,
  costSentence,
  deleteRefusal,
  storedHere,
} from "@/routes/admin/settings/root-folders/root-words";

const LIBRARY_PATH = settingsSection("library").path;

function KeyValue({ label, value }: { label: string; value: ReactNode }) {
  return (
    <div className="flex min-h-14 items-center justify-between gap-3 px-4 py-2.5 text-body-m">
      <span className="text-muted-foreground">{label}</span>
      <span className="text-right">{value}</span>
    </div>
  );
}

const PHONE_GROUP_HEADING =
  "flex min-h-6 items-center justify-between gap-3 text-small text-muted-foreground";

function RootFacts({ folder }: { folder: RootFolderView }) {
  const unusable = rootStateChip(folder.state);
  return (
    <div className={SETTINGS_CARD}>
      {unusable === null ? null : (
        <KeyValue label="Folder" value={<StatusChip status={unusable} />} />
      )}
      <KeyValue label="Media type" value={MEDIA[folder.media_type].label} />
      <KeyValue
        label="Stored here"
        value={`${storedHere(folder)} · ${formatBytes(folder.size_bytes)}`}
      />
      {folder.free_bytes === null ? null : (
        <KeyValue label="Free space" value={formatBytes(folder.free_bytes)} />
      )}
    </div>
  );
}

function RootImports({ folder }: { folder: RootFolderView }) {
  const accept = useAcceptCopies();
  const at = folder.hardlink_checked_at;
  return (
    <section aria-labelledby="root-imports" className="mt-2 flex flex-col gap-2">
      <div className={PHONE_GROUP_HEADING}>
        <h2 id="root-imports" className="font-semibold">
          How imports land
        </h2>
        {at === null ? null : <span className="text-caption">Checked {checkedText(at)}</span>}
      </div>
      <div className={SETTINGS_CARD}>
        {folder.hardlink.map((check) => (
          <div key={check.client} className="flex items-start justify-between gap-4 px-4 py-3">
            <div className="min-w-0">
              <p className="text-body-m font-medium">{check.client}</p>
              <p className="text-small wrap-anywhere text-muted-foreground first-letter:uppercase">
                {clientReason(check)}
              </p>
            </div>
            <StatusChip
              status={hardlinkChip(check.state, { short: true })}
              variant="line"
              className="mt-0.5 shrink-0 text-small"
            />
          </div>
        ))}
        {copies(folder) ? (
          <div className="flex flex-col gap-3 px-4 py-3">
            <p className="text-small text-muted-foreground">{costSentence(folder)}</p>
            <Button
              variant="outline"
              className="h-11 w-full text-body-m font-medium"
              disabled={accept.isPending}
              onClick={() => accept.mutate(folder)}
            >
              {accept.isPending ? "Accepting…" : "Accept copies"}
            </Button>
            {accept.isError ? (
              <RowError error={accept.error} fallback="Copies could not be accepted." />
            ) : null}
          </div>
        ) : null}
      </div>
    </section>
  );
}

function RootDelete({ folder, onDeleted }: { folder: RootFolderView; onDeleted: () => void }) {
  const { remove, dialog } = useDeleteRootFolder();
  const [deleteError, setDeleteError] = useState<unknown>(null);
  const refusal = deleteRefusal(folder);
  const handleDelete = () => {
    setDeleteError(null);
    remove(folder)
      .then((deleted) => {
        if (deleted) {
          onDeleted();
        }
      })
      .catch((error: unknown) => setDeleteError(error));
  };
  return (
    <section aria-labelledby="root-delete" className="mt-2 flex flex-col gap-2">
      <h2 id="root-delete" className={cn(PHONE_GROUP_HEADING, "font-semibold")}>
        Delete
      </h2>
      <div className={cn(SETTINGS_CARD, "flex flex-col gap-2 px-4 py-3")}>
        <Button
          variant="outline"
          className="h-11 w-full text-body-m font-medium text-status-failed"
          disabled={refusal !== null}
          onClick={handleDelete}
        >
          <Trash2 aria-hidden />
          Delete root folder
        </Button>
        {refusal === null ? null : <p className="text-small text-muted-foreground">{refusal}</p>}
        {deleteError === null ? null : (
          <RowError error={deleteError} fallback="The root folder could not be deleted." />
        )}
      </div>
      {dialog}
    </section>
  );
}

function RootPage({ folder }: { folder: RootFolderView }) {
  const [deleted, setDeleted] = useState(false);
  if (deleted) {
    return <Navigate to={LIBRARY_PATH} replace />;
  }
  return (
    <div className="flex flex-col gap-4">
      <PageHeader title={folder.path} mono back={{ label: "Library", to: LIBRARY_PATH }} />
      <RootFacts folder={folder} />
      {folder.state === "ready" && folder.hardlink.length > 0 ? (
        <RootImports folder={folder} />
      ) : null}
      <RootDelete folder={folder} onDeleted={() => setDeleted(true)} />
    </div>
  );
}

/** The phone's page of one root folder, pushed from Settings › Library; from `lg` the folder is a Library row. */
export function RootFolderPage() {
  const layout = useLayout();
  const { id } = useParams();
  const list = useQuery(queries.rootFolders());
  if (layout === "desktop") {
    return <Navigate to={settingsHref("library", "root-folders")} replace />;
  }
  return (
    <QueryBand
      query={list}
      loading={<Skeleton aria-hidden className="h-40 w-full rounded-lg" />}
      fallbackMessage="Couldn't load the root folder."
    >
      {(folders) => {
        const folder = folders.find((candidate) => String(candidate.id) === id);
        return folder === undefined ? (
          <Navigate to={LIBRARY_PATH} replace />
        ) : (
          <RootPage folder={folder} />
        );
      }}
    </QueryBand>
  );
}
