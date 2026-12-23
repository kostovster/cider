import { Lock } from "lucide-react";

/** "Saved" for a stored secret, which is never sent back. */
export function SavedPill() {
  return (
    <span className="inline-flex h-6 items-center gap-1.5 rounded-md bg-secondary px-2 text-caption font-medium text-muted-on-fill">
      <Lock aria-hidden className="size-3.5" />
      Saved
    </span>
  );
}
