import { useState } from "react";
import { useMutation, useQuery } from "@tanstack/react-query";
import { toast } from "sonner";

import { api, ApiError, type CreateRootFolderRequest, type LibraryMediaView } from "@/lib/api";
import { LIBRARY_MEDIA, MEDIA, libraryMediaOf } from "@/lib/libraryMedia";
import { queries } from "@/lib/queries";
import { useRootFoldersChanged } from "@/hooks/useRootFoldersChanged";
import { BrowsePicker } from "@/components/blocks/browse-picker";
import { useGuardedClose } from "@/components/primitives/guarded-dialog";
import { RowError } from "@/components/primitives/row-error";
import type { GuardId } from "@/components/primitives/unsaved-changes";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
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
