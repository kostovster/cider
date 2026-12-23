import { useRef, useState, type RefObject } from "react";
import { useQuery } from "@tanstack/react-query";
import { Ellipsis, Plus, Trash2 } from "lucide-react";

import type { RootFolderView } from "@/lib/api";
import { formatUnixDayMonth } from "@/lib/format";
import { MEDIA } from "@/lib/libraryMedia";
import { queries } from "@/lib/queries";
import { settingsSection } from "@/lib/settingsSections";
import { rootFolderChip } from "@/lib/status/connections";
import { cn } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { QueryBand } from "@/components/blocks/query-band";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";
import { AddRootFolderDialog } from "@/routes/admin/settings/root-folders/AddRootFolderDialog";
import {
  useAcceptCopies,
  useDeleteRootFolder,
} from "@/routes/admin/settings/root-folders/root-actions";
import {
  checkedAt,
  copies,
  costSentence,
  deleteRefusal,
  rootLine,
  storedHere,
} from "@/routes/admin/settings/root-folders/root-words";

const ROOT_PAGE = `${settingsSection("library").path}/root-folders`;

function RootMenu({
  folder,
  onDelete,
}: {
  folder: RootFolderView;
  onDelete: (trigger: HTMLButtonElement | null) => void;
}) {
  const trigger = useRef<HTMLButtonElement>(null);
  const refusal = deleteRefusal(folder);
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          ref={trigger}
          variant="ghost"
          size="icon"
          className="text-foreground"
          aria-label={`Actions for ${folder.path}`}
        >
          <Ellipsis aria-hidden />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-80">
        <DropdownMenuItem
          variant={refusal === null ? "destructive" : "default"}
          disabled={refusal !== null}
          className="items-start data-[disabled]:text-muted-foreground data-[disabled]:opacity-100"
          onSelect={() => onDelete(trigger.current)}
        >
          <Trash2 aria-hidden className="mt-0.5" />
          <span className="flex flex-col gap-0.5">
            <span className="text-body font-medium">Delete root folder</span>
            {refusal === null ? null : <span className="text-small font-normal">{refusal}</span>}
          </span>
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function DesktopRoot({
  folder,
  onDelete,
}: {
  folder: RootFolderView;
  onDelete: (trigger: HTMLButtonElement | null) => void;
}) {
  const accept = useAcceptCopies();
  const chip = rootFolderChip(folder);
  return (
    <div data-testid={`root-folder-row-${folder.id}`} className={copies(folder) ? "pb-3" : ""}>
      <SettingsRow
        leading={<RowTile icon={MEDIA[folder.media_type].icon} />}
        title={folder.path}
        mono
        {...(chip === null ? {} : { chip })}
        detail={rootLine(folder)}
        actions={<RootMenu folder={folder} onDelete={onDelete} />}
      />
      {copies(folder) ? (
        <div className="mr-4 ml-16 flex flex-wrap items-center gap-3">
          <span className="min-w-0 flex-1 text-body">{costSentence(folder)}</span>
          <Button
            variant="outline"
            className={DESKTOP_ROW_ACTION}
            disabled={accept.isPending}
            onClick={() => accept.mutate(folder)}
          >
            {accept.isPending ? "Accepting…" : "Accept copies"}
          </Button>
        </div>
      ) : null}
      {accept.isError ? (
        <div className="mr-4 ml-16">
          <RowError error={accept.error} fallback="Copies could not be accepted." />
        </div>
      ) : null}
    </div>
  );
}

function PhoneRoots({ folders, onAdd }: { folders: RootFolderView[]; onAdd: () => void }) {
  return (
    <div className={SETTINGS_CARD}>
      {folders.map((folder) => {
        const chip = rootFolderChip(folder, { dated: false });
        return (
          <SettingsRow
            key={folder.id}
            leading={<RowTile icon={MEDIA[folder.media_type].icon} />}
            title={folder.path}
            mono
            detail={
              <>
                {chip === null ? null : (
                  <>
                    <StatusChip status={chip} variant="inline" />
                    {" · "}
                  </>
                )}
                {storedHere(folder)}
              </>
            }
            to={`${ROOT_PAGE}/${folder.id}`}
          />
        );
      })}
      <button
        type="button"
        onClick={onAdd}
        className="flex min-h-12 w-full items-center px-4 py-2 text-left text-body-m font-medium text-link outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
      >
        Add root folder
      </button>
    </div>
  );
}

function DesktopRoots({
  folders,
  addButton,
}: {
  folders: RootFolderView[];
  addButton: RefObject<HTMLButtonElement | null>;
}) {
  const { remove, dialog } = useDeleteRootFolder();
  const [deleteError, setDeleteError] = useState<{ id: number; error: unknown } | null>(null);

  const handleDelete = (folder: RootFolderView, trigger: HTMLButtonElement | null) => {
    setDeleteError(null);
    remove(folder, (deleted) => (deleted ? addButton.current : trigger)).catch((error: unknown) => {
      setDeleteError({ id: folder.id, error });
    });
  };

  if (folders.length === 0) {
    return (
      <div className={cn(SETTINGS_CARD, "px-4 py-3 text-small text-muted-foreground")}>
        No root folders yet. Add a path so cider knows where to store media.
      </div>
    );
  }
  return (
    <div className={SETTINGS_CARD}>
      {folders.map((folder) => (
        <div key={folder.id}>
          <DesktopRoot folder={folder} onDelete={(trigger) => handleDelete(folder, trigger)} />
          {deleteError?.id === folder.id ? (
            <div className="-mt-1.5 pb-2.5 pl-16">
              <RowError
                error={deleteError.error}
                fallback="The root folder could not be deleted."
              />
            </div>
          ) : null}
        </div>
      ))}
      {dialog}
    </div>
  );
}

/** Settings › Library's root folders: each with how imports land in it, and Add root folder. */
export function RootFoldersGroup() {
  const layout = useLayout();
  const [addOpen, setAddOpen] = useState(false);
  const addButton = useRef<HTMLButtonElement>(null);
  const list = useQuery(queries.rootFolders());
  const at = checkedAt(list.data ?? []);
  const phone = layout === "phone";

  return (
    <SettingsGroup
      anchor="root-folders"
      title="Root folders"
      drawn
      {...(list.data ? { count: list.data.length } : {})}
      {...(phone
        ? {}
        : {
            ...(at === null
              ? {}
              : {
                  status: (
                    <span className="text-small text-muted-foreground">
                      Checked {formatUnixDayMonth(at)}
                    </span>
                  ),
                }),
            actions: (
              <Button
                ref={addButton}
                variant="outline"
                className={DESKTOP_ROW_ACTION}
                onClick={() => setAddOpen(true)}
              >
                <Plus aria-hidden />
                Add root folder
              </Button>
            ),
          })}
    >
      <QueryBand
        query={list}
        loading={<Skeleton aria-hidden className="h-16 w-full rounded-lg" />}
        fallbackMessage="Couldn't load the root folders."
      >
        {(data) =>
          phone ? (
            <PhoneRoots folders={data} onAdd={() => setAddOpen(true)} />
          ) : (
            <DesktopRoots folders={data} addButton={addButton} />
          )
        }
      </QueryBand>
      <AddRootFolderDialog open={addOpen} onOpenChange={setAddOpen} />
    </SettingsGroup>
  );
}
