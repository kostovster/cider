import { useState } from "react";
import { Controller, useForm, type Control } from "react-hook-form";
import { zodResolver } from "@hookform/resolvers/zod";
import { z } from "zod";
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
import { absolutePath } from "@/routes/admin/settings/absolute-path";

const ROOT_FOLDER_FORM = z.object({
  media: z.enum(LIBRARY_MEDIA),
  // A blank path only holds Add back: the dialog says nothing of it.
  path: absolutePath({ blank: "", relative: "Path must be absolute (start with /)." }),
});

type RootFolderValues = z.infer<typeof ROOT_FOLDER_FORM>;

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
  const form = useForm<RootFolderValues>({
    resolver: zodResolver(ROOT_FOLDER_FORM),
    defaultValues: { media: "movies", path: "" },
    mode: "onChange",
  });
  const picked = form.watch("media");
  const mediaType = media ?? picked;
  const [browseOpen, setBrowseOpen] = useState(false);
  const [browseAt, setBrowseAt] = useState<string>();
  // The path field works without the picker, so a list that is empty or fails says nothing.
  const folders = useQuery({ ...queries.browse(""), enabled: open }).data ?? [];

  const close = () => {
    form.reset();
    create.reset();
    onOpenChange(false);
  };
  const guard = useGuardedClose({
    isDirty: form.formState.isDirty,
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
  const handleAdd = form.handleSubmit(({ path }) => create.mutate({ media_type: mediaType, path }));
  const handlePick = (path: string) => {
    form.setValue("path", path, { shouldDirty: true, shouldValidate: true });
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
            {media === undefined ? <MediaField control={form.control} /> : null}
            <PathField
              control={form.control}
              example={EXAMPLE_PATHS[mediaType]}
              folders={folders}
              adding={create.isPending}
              refusal={create.error}
              onType={create.reset}
              onBrowse={handleBrowse}
            />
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
              // Fire-and-forget is safe: a refused add shows its reason under the path.
              onClick={() => void handleAdd()}
              disabled={create.isPending || !form.formState.isValid}
            >
              {create.isPending ? "Adding…" : "Add"}
            </Button>
          </DialogFooter>
        </DialogContent>

        <BrowsePicker
          open={browseOpen}
          onOpenChange={setBrowseOpen}
          onSelect={handlePick}
          {...(browseAt === undefined ? {} : { openAt: browseAt })}
        />
      </Dialog>
      {guard.discardDialog}
    </>
  );
}

function MediaField({ control }: { control: Control<RootFolderValues> }) {
  return (
    <div className="flex flex-col gap-2">
      <Label htmlFor="root-media-type">Media type</Label>
      <Controller
        control={control}
        name="media"
        render={({ field }) => (
          <Select
            value={field.value}
            onValueChange={(value) => {
              const next = libraryMediaOf(value);
              if (next !== null) {
                field.onChange(next);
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
        )}
      />
    </div>
  );
}

function PathField({
  control,
  example,
  folders,
  adding,
  refusal,
  onType,
  onBrowse,
}: {
  control: Control<RootFolderValues>;
  example: string;
  folders: readonly { path: string }[];
  adding: boolean;
  // None while an add runs, so neither are the folders offered under it.
  refusal: Error | null;
  onType: () => void;
  onBrowse: (at?: string) => void;
}) {
  const offered =
    refusal instanceof ApiError && refusal.status === BAD_REQUEST
      ? folders.slice(0, OFFERED_FOLDERS)
      : [];
  return (
    <Controller
      control={control}
      name="path"
      render={({ field, fieldState }) => (
        <div className="flex flex-col gap-2">
          <Label htmlFor="root-path">Path</Label>
          <div className="flex flex-wrap items-center gap-2">
            <Input
              id="root-path"
              {...field}
              onChange={(event) => {
                field.onChange(event);
                onType();
              }}
              disabled={adding}
              placeholder={example}
              className="flex-1 basis-32 font-mono"
            />
            {folders.length > 0 ? (
              <Button
                type="button"
                variant="outline"
                className="max-lg:h-11"
                disabled={adding}
                onClick={() => onBrowse()}
              >
                Browse
              </Button>
            ) : null}
          </div>
          {fieldState.error?.message ? (
            <p className="text-sm text-destructive">{fieldState.error.message}</p>
          ) : null}
          {refusal === null ? null : (
            <RowError error={refusal} fallback="The root folder could not be added." />
          )}
          {offered.length > 0 ? (
            <div className="flex flex-wrap items-center gap-2">
              <p className="w-full text-small text-muted-foreground">cider sees</p>
              {offered.map((folder) => (
                <Button
                  key={folder.path}
                  type="button"
                  variant="outline"
                  className="h-11 max-w-full font-mono lg:h-8"
                  onClick={() => onBrowse(folder.path)}
                >
                  <span className="truncate">{folder.path}</span>
                </Button>
              ))}
            </div>
          ) : null}
        </div>
      )}
    />
  );
}
