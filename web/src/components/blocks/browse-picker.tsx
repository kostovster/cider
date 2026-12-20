/**
 * BrowsePicker. A filesystem/root-folder picker for
 * path fields. Opens a dialog, browses the server filesystem one directory at a
 * time via `api.browseDir`, and calls `onSelect` with the chosen absolute path.
 */
import { useEffect, useState } from "react";
import { useQuery } from "@tanstack/react-query";

import { api, errorMessage } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { ErrorState } from "@/components/primitives/error-state";
import { FormSkeleton } from "@/components/primitives/skeletons";
import { cn } from "@/lib/utils";

export interface BrowsePickerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Absolute path to start browsing from; empty opens at the configured roots. */
  startPath?: string;
  onSelect: (path: string) => void;
  title?: string;
}

function parentPath(path: string): string | null {
  if (path === "/" || path === "") {
    return null;
  }
  const trimmed = path.replace(/\/+$/, "");
  const idx = trimmed.lastIndexOf("/");
  if (idx <= 0) {
    return "/";
  }
  return trimmed.slice(0, idx);
}

function splitLeaf(path: string): { prefix: string; leaf: string } {
  const trimmed = path.replace(/\/+$/, "");
  const idx = trimmed.lastIndexOf("/");
  if (idx < 0 || trimmed === "") {
    return { prefix: "", leaf: path };
  }
  return { prefix: trimmed.slice(0, idx + 1), leaf: trimmed.slice(idx + 1) };
}

export function BrowsePicker({
  open,
  onOpenChange,
  startPath = "",
  onSelect,
  title = "Choose root folder",
}: BrowsePickerProps) {
  const [path, setPath] = useState(startPath);
  const [selected, setSelected] = useState(startPath);
  const entries = useQuery({
    queryKey: queryKeys.browse(path),
    queryFn: ({ signal }) => api.browseDir(path, signal),
    enabled: open,
  });

  useEffect(() => {
    setSelected(path);
  }, [path]);

  const parent = parentPath(path);
  const { prefix: pathPrefix, leaf: pathLeaf } = splitLeaf(path);
  const handleCommit = () => {
    onSelect(selected);
    onOpenChange(false);
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        className="gap-0 overflow-hidden rounded-lg p-0 sm:max-w-[460px]"
      >
        <div className="flex items-center justify-between border-b border-border px-[18px] py-[14px]">
          <DialogTitle className="text-sm leading-none font-semibold">{title}</DialogTitle>
          <button
            type="button"
            aria-label="Close"
            className="rounded-xs text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
            onClick={() => onOpenChange(false)}
          >
            ✕
          </button>
        </div>
        <p
          className="truncate border-b border-border px-[18px] py-[10px] font-mono text-xs"
          title={path}
        >
          <span className="text-muted-foreground">{pathPrefix}</span>
          <span className="text-foreground">{pathLeaf}</span>
        </p>
        <div className="max-h-72 overflow-y-auto p-1.5">
          {entries.isLoading ? (
            <FormSkeleton fields={3} className="p-2" />
          ) : entries.error ? (
            <ErrorState
              message={errorMessage(entries.error, "Failed to list this folder.")}
              // refetch never rejects; a failure renders this error state again.
              onRetry={() => void entries.refetch()}
            />
          ) : (
            <div className="flex flex-col">
              {parent !== null ? (
                <button
                  type="button"
                  className="flex w-full items-center gap-[11px] rounded-md px-3 py-[9px] text-left text-[13px] text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                  onClick={() => setPath(parent)}
                >
                  <span aria-hidden className="opacity-60">
                    ↰
                  </span>
                  ..
                </button>
              ) : null}
              <ul role="listbox" aria-label="Folders" className="flex flex-col">
                {entries.data?.map((entry) => {
                  const isSelected = entry.path === selected;
                  return (
                    <li key={entry.path} className="contents">
                      <button
                        type="button"
                        role="option"
                        aria-selected={isSelected}
                        className={cn(
                          "flex w-full items-center gap-[11px] rounded-md px-3 py-[9px] text-left text-[13px] focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
                          isSelected
                            ? "bg-link/15 text-foreground"
                            : "text-foreground hover:bg-accent",
                        )}
                        onClick={() => setSelected(entry.path)}
                        onDoubleClick={() => setPath(entry.path)}
                        onKeyDown={(event) => {
                          if (event.key === "ArrowRight") {
                            event.preventDefault();
                            setPath(entry.path);
                          } else if (event.key === "ArrowLeft" && parent !== null) {
                            event.preventDefault();
                            setPath(parent);
                          }
                        }}
                      >
                        <span
                          aria-hidden
                          className={isSelected ? "text-link" : "text-muted-foreground"}
                        >
                          ▸
                        </span>
                        <span className="truncate">{entry.name}</span>
                      </button>
                    </li>
                  );
                })}
              </ul>
              {entries.data?.length === 0 ? (
                <p className="px-3 py-[9px] text-[13px] text-muted-foreground">No subfolders.</p>
              ) : null}
            </div>
          )}
        </div>
        <div className="flex justify-end gap-2.5 border-t border-border px-[18px] py-[14px]">
          <Button
            variant="outline"
            className="px-[14px] py-[7px]"
            onClick={() => onOpenChange(false)}
          >
            Cancel
          </Button>
          <Button className="px-4 py-[7px]" onClick={handleCommit}>
            Use this folder
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
