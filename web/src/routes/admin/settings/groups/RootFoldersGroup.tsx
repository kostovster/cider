import { useRef, useState, type ReactNode, type RefObject } from "react";
import { Navigate, useParams } from "react-router";
import { useMutation, useQuery } from "@tanstack/react-query";
import { toast } from "sonner";
import { Ellipsis, Plus, Trash2 } from "lucide-react";

import { api, ApiError } from "@/lib/api";
import type {
  CreateRootFolderRequest,
  LibraryMediaView,
  RootFolderHardlinkView,
  RootFolderView,
} from "@/lib/api";
import {
  dotJoin,
  formatBytes,
  formatClock,
  formatCountOf,
  formatList,
  formatUnixDayMonth,
} from "@/lib/format";
import { queries } from "@/lib/queries";
import { settingsHref, settingsSection } from "@/lib/settingsSections";
import { hardlinkChip, rootFolderChip, rootStateChip } from "@/lib/status/connections";
import { cn, unreachable } from "@/lib/utils";
import { useLayout } from "@/hooks/useLayout";
import { useRootFoldersChanged } from "@/hooks/useRootFoldersChanged";
import { ConfirmCancelledError, useConfirmDialog } from "@/components/primitives/confirm-dialog";
import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import type { GuardId } from "@/components/primitives/unsaved-changes";
import { PageHeader } from "@/components/primitives/page-header";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import { LIBRARY_MEDIA, MEDIA, libraryMediaOf } from "@/lib/libraryMedia";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { RowTile, SETTINGS_CARD, SettingsRow } from "@/components/blocks/settings-row";
import { BrowsePicker } from "@/components/blocks/browse-picker";
import { QueryBand } from "@/components/blocks/query-band";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";

const DEFAULT_MEDIA_TYPE: LibraryMediaView = "movies";

const EXAMPLE_PATHS = {
  movies: "/media/movies",
  tv: "/media/tv",
  music: "/media/music",
} as const satisfies Record<LibraryMediaView, string>;

// A refused path is answered with this many of the folders cider sees.
const OFFERED_FOLDERS = 6;
const BAD_REQUEST = 400;

const LIBRARY_PATH = settingsSection("library").path;
const ROOT_PAGE = `${LIBRARY_PATH}/root-folders`;

function storedHere(folder: RootFolderView): string {
  return formatCountOf(folder.title_count, MEDIA[folder.media_type]);
}

function freeSpace(folder: RootFolderView): string | null {
  return folder.free_bytes === null ? null : `${formatBytes(folder.free_bytes)} free`;
}

function rootLine(folder: RootFolderView): string {
  return dotJoin([
    MEDIA[folder.media_type].label,
    storedHere(folder),
    formatBytes(folder.size_bytes),
    freeSpace(folder),
  ]);
}

function clientReason(check: RootFolderHardlinkView): string {
  const downloads = check.downloads === null ? "" : ` (${check.downloads})`;
  switch (check.state) {
    case "linked":
      return check.downloads === null
        ? "same filesystem as its downloads"
        : `downloads in ${check.downloads}, same filesystem`;
    case "copies":
    case "copies_accepted":
      return `different filesystem than ${check.client}'s downloads${downloads}`;
    case "untested":
      return check.reason ?? "not tested";
    default:
      return unreachable(check.state, `unknown hardlink state: ${JSON.stringify(check.state)}`);
  }
}

function copies(folder: RootFolderView): boolean {
  return folder.state === "ready" && folder.hardlink.some((check) => check.state === "copies");
}

function costSentence(folder: RootFolderView): string {
  const clients = folder.hardlink
    .filter((check) => check.state === "copies")
    .map((check) => check.client);
  const verb = clients.length === 1 ? "downloads" : "download";
  return `${formatList(clients)} ${verb} to another filesystem, so each import here is a full copy.`;
}

function deleteRefusal(folder: RootFolderView): string | null {
  if (folder.title_count === 0) {
    return null;
  }
  const verb = folder.title_count === 1 ? "is" : "are";
  return `${storedHere(folder)} ${verb} stored here. Move them to another root folder or delete them first.`;
}

function checkedAt(folders: readonly RootFolderView[]): number | null {
  return folders.find((folder) => folder.hardlink_checked_at !== null)?.hardlink_checked_at ?? null;
}

function checkedText(at: number): string {
  return `${formatUnixDayMonth(at)}, ${formatClock(at)}`;
}

function useAcceptCopies() {
  const rootFoldersChanged = useRootFoldersChanged();
  return useMutation({
    mutationFn: (folder: RootFolderView) => api.acceptRootFolderCopies(folder.id),
    onSuccess: (_, folder) => {
      toast.success(`Copies accepted for ${folder.path}`);
    },
    onSettled: rootFoldersChanged,
  });
}

function useDeleteRootFolder() {
  const rootFoldersChanged = useRootFoldersChanged();
  const { confirm, dialog } = useConfirmDialog();
  // False after a cancel, or a Close on a refused delete.
  const remove = async (
    folder: RootFolderView,
    returnFocus?: (deleted: boolean) => HTMLElement | null,
  ): Promise<boolean> => {
    try {
      await confirm({
        title: "Delete root folder?",
        description: `${folder.path} leaves the root folders. Files on disk are not removed.`,
        confirmLabel: "Delete",
        action: () => api.deleteRootFolder(folder.id),
        ...(returnFocus === undefined ? {} : { returnFocus }),
      });
      toast.success("Root folder removed");
      return true;
    } catch (err) {
      if (!(err instanceof ConfirmCancelledError)) {
        throw err;
      }
      return false;
    } finally {
      // A refused delete may still mean the list moved on, so refresh however it ends.
      await rootFoldersChanged();
    }
  };
  return { remove, dialog };
}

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

export function AddRootFolderDialog({
  open,
  onOpenChange,
  guardId = "library.root-folders",
  media,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  guardId?: GuardId;
  /** What the folder holds, when the caller has chosen it: the dialog then names it and does not ask. */
  media?: LibraryMediaView | undefined;
}) {
  const rootFoldersChanged = useRootFoldersChanged();
  const [picked, setPicked] = useState(DEFAULT_MEDIA_TYPE);
  const mediaType = media ?? picked;
  const [path, setPath] = useState("");
  const [browseOpen, setBrowseOpen] = useState(false);
  const [browseAt, setBrowseAt] = useState<string>();
  // The path field works without the picker, so a list that is empty or fails says nothing.
  const folders = useQuery({ ...queries.browse(""), enabled: open }).data ?? [];
  const trimmedPath = path.trim();
  const pathIsRelative = trimmedPath.length > 0 && !trimmedPath.startsWith("/");

  const close = () => {
    setPicked(DEFAULT_MEDIA_TYPE);
    setPath("");
    create.reset();
    onOpenChange(false);
  };
  const guard = useGuardedClose({
    isDirty: path !== "" || picked !== DEFAULT_MEDIA_TYPE,
    onClose: close,
    guardId,
    guardLabel: "Add root folder",
  });

  const create = useMutation({
    mutationFn: (body: CreateRootFolderRequest) => api.createRootFolder(body),
    onSuccess: () => {
      toast.success("Root folder added");
      // The refetch never rejects, and the dialog closes without waiting for it.
      void rootFoldersChanged();
      close();
    },
  });
  const offered =
    create.error instanceof ApiError && create.error.status === BAD_REQUEST
      ? folders.slice(0, OFFERED_FOLDERS)
      : [];
  const handlePath = (next: string) => {
    setPath(next);
    create.reset();
  };
  const handleBrowse = (at?: string) => {
    setBrowseAt(at);
    setBrowseOpen(true);
  };

  return (
    <>
      {/* An add in flight holds the dialog open: a discard would not stop the request. */}
      <Dialog
        open={open}
        onOpenChange={(next) => {
          if (!create.isPending) {
            guard.onOpenChange(next);
          }
        }}
      >
        <DialogContent data-visual-scope {...(create.isPending ? {} : guard.contentProps)}>
          <DialogHeader>
            <DialogTitle>
              {media === undefined ? "Add root folder" : `${MEDIA[media].label} folder`}
            </DialogTitle>
            <DialogDescription className="sr-only">
              {media === undefined
                ? "Choose what the folder holds and where it is on the server."
                : "Choose where the folder is on the server."}
            </DialogDescription>
          </DialogHeader>
          <div className="flex flex-col gap-4">
            {media === undefined ? (
              <div className="flex flex-col gap-2">
                <Label htmlFor="root-media-type">Media type</Label>
                <Select
                  value={picked}
                  onValueChange={(value) => {
                    const next = libraryMediaOf(value);
                    if (next !== null) {
                      setPicked(next);
                    }
                  }}
                >
                  <SelectTrigger id="root-media-type">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {LIBRARY_MEDIA.map((library) => (
                      <SelectItem key={library} value={library}>
                        {MEDIA[library].label}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
            ) : null}

            <div className="flex flex-col gap-2">
              <Label htmlFor="root-path">Path</Label>
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  id="root-path"
                  value={path}
                  onChange={(e) => handlePath(e.target.value)}
                  placeholder={EXAMPLE_PATHS[mediaType]}
                  className="flex-1 basis-32 font-mono"
                />
                {folders.length > 0 ? (
                  <Button
                    type="button"
                    variant="outline"
                    className="max-lg:h-11"
                    onClick={() => handleBrowse()}
                  >
                    Browse
                  </Button>
                ) : null}
              </div>
              {pathIsRelative ? (
                <p className="text-sm text-destructive">Path must be absolute (start with /).</p>
              ) : null}
              {create.isError ? (
                <RowError error={create.error} fallback="The root folder could not be added." />
              ) : null}
              {offered.length > 0 ? (
                <div className="flex flex-wrap items-center gap-2">
                  <p className="w-full text-small text-muted-foreground">cider sees</p>
                  {offered.map((folder) => (
                    <Button
                      key={folder.path}
                      type="button"
                      variant="outline"
                      className="h-11 max-w-full font-mono lg:h-8"
                      onClick={() => handleBrowse(folder.path)}
                    >
                      <span className="truncate">{folder.path}</span>
                    </Button>
                  ))}
                </div>
              ) : null}
            </div>
          </div>
          <DialogFooter>
            <Button
              variant="outline"
              className="max-lg:h-11"
              onClick={guard.requestClose}
              disabled={create.isPending}
            >
              Cancel
            </Button>
            <Button
              className="max-lg:h-11"
              onClick={() => create.mutate({ media_type: mediaType, path: trimmedPath })}
              disabled={create.isPending || trimmedPath.length === 0 || pathIsRelative}
            >
              {create.isPending ? "Adding…" : "Add"}
            </Button>
          </DialogFooter>
        </DialogContent>

        <BrowsePicker
          open={browseOpen}
          onOpenChange={setBrowseOpen}
          onSelect={handlePath}
          {...(browseAt === undefined ? {} : { openAt: browseAt })}
        />
      </Dialog>
      {guard.discardDialog}
    </>
  );
}
