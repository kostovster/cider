import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { ChevronRight, CornerLeftUp, Folder } from "lucide-react";

import { errorMessage } from "@/lib/api";
import { queries } from "@/lib/queries";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { ErrorState } from "@/components/primitives/error-state";
import { FormSkeleton } from "@/components/primitives/skeletons";

// The path that lists the folders cider sees.
const LIST = "";

const ROW =
  "flex min-h-11 w-full items-center gap-3 rounded-md px-3 py-2 text-left text-body hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none lg:min-h-9";

function parentOf(path: string): string {
  return path.slice(0, path.lastIndexOf("/"));
}

export interface BrowsePickerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The folder to open in; the folders cider sees by default. */
  openAt?: string;
  onSelect: (path: string) => void;
}

/** A dialog that walks the server's folders, one tap a step, and hands the open one to `onSelect`. */
export function BrowsePicker({ open, onOpenChange, ...picker }: BrowsePickerProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent data-visual-scope className="gap-0">
        <DialogHeader>
          <DialogTitle>Choose a folder</DialogTitle>
          <DialogDescription className="sr-only">
            Open a folder on the server, then use it.
          </DialogDescription>
        </DialogHeader>
        <Picker {...picker} onClose={() => onOpenChange(false)} />
      </DialogContent>
    </Dialog>
  );
}

function Picker({
  openAt,
  onSelect,
  onClose,
}: Pick<BrowsePickerProps, "openAt" | "onSelect"> & { onClose: () => void }) {
  const [walkedTo, setWalkedTo] = useState(openAt);
  const roots = useQuery(queries.browse(LIST));
  const [only, ...others] = roots.data ?? [];
  const path = walkedTo ?? (only !== undefined && others.length === 0 ? only.path : LIST);
  const entries = useQuery(queries.browse(path));
  const handleUp = () => {
    const listed = roots.data?.some((root) => root.path === path);
    setWalkedTo(listed ? LIST : parentOf(path));
  };
  const handleUse = () => {
    onSelect(path);
    onClose();
  };

  return (
    <>
      <p
        className={cn(
          "-mx-6 truncate border-b border-border px-6 py-2.5 text-small",
          path === LIST ? "text-muted-foreground" : "font-mono",
        )}
        title={path}
      >
        {path === LIST ? "Folders cider sees" : path}
      </p>
      <div className="-mx-6 max-h-72 overflow-y-auto px-3 py-1.5">
        <ul aria-label="Folders" className="flex flex-col">
          {path === LIST ? null : (
            <li>
              <button
                type="button"
                className={cn(ROW, "text-muted-foreground hover:text-foreground")}
                onClick={handleUp}
              >
                <CornerLeftUp aria-hidden className="size-4 shrink-0" />
                Up one folder
              </button>
            </li>
          )}
          {entries.data?.map((entry) => (
            <li key={entry.path}>
              <button type="button" className={ROW} onClick={() => setWalkedTo(entry.path)}>
                <Folder aria-hidden className="size-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0 flex-1 truncate">{entry.name}</span>
                <ChevronRight aria-hidden className="size-4 shrink-0 text-muted-foreground" />
              </button>
            </li>
          ))}
        </ul>
        {entries.isLoading ? <FormSkeleton fields={3} className="p-2" /> : null}
        {entries.error ? (
          <ErrorState
            message={errorMessage(entries.error, "Failed to list this folder.")}
            // refetch never rejects; a failure renders this error state again.
            onRetry={() => void entries.refetch()}
          />
        ) : null}
        {entries.data?.length === 0 && path !== LIST ? (
          <p className="px-3 py-2 text-body text-muted-foreground">No folders in here.</p>
        ) : null}
      </div>
      <DialogFooter>
        <Button variant="outline" className="max-lg:h-11" onClick={onClose}>
          Cancel
        </Button>
        <Button className="max-lg:h-11" disabled={path === LIST} onClick={handleUse}>
          Use this folder
        </Button>
      </DialogFooter>
    </>
  );
}
