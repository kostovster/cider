import { cn } from "@/lib/utils";
import { Artwork } from "@/components/primitives/artwork";
import { kindThumb } from "@/components/primitives/kind-thumb";
import type { ThumbKind } from "@/components/blocks/command-palette/hits";
import { Skeleton } from "@/components/ui/skeleton";

export function Thumb({
  url,
  kind,
  phone,
}: {
  url: string | null;
  kind: ThumbKind;
  phone: boolean;
}) {
  const thumb = kindThumb(kind, url);
  return (
    <Artwork
      thumb={thumb}
      size="w92"
      lazy
      className={cn(
        "shrink-0 overflow-hidden rounded-[4px] bg-secondary",
        thumb.shape === "poster"
          ? phone
            ? "h-15 w-10"
            : "h-12 w-8"
          : phone
            ? "size-11"
            : "size-10",
        thumb.shape === "round" && "rounded-full",
      )}
      glyphClassName="size-[40%]"
    />
  );
}

export function GroupSkeleton() {
  return (
    <div className="flex flex-col gap-2 px-2 py-2" aria-hidden>
      {[0, 1, 2].map((i) => (
        <div key={i} className="flex items-center gap-3">
          <Skeleton className="h-12 w-8 rounded-sm" />
          <Skeleton className="h-4 w-40" />
        </div>
      ))}
    </div>
  );
}

export const GROUP =
  "p-2 [&_[cmdk-group-heading]]:flex [&_[cmdk-group-heading]]:h-7 [&_[cmdk-group-heading]]:items-center [&_[cmdk-group-heading]]:px-2 [&_[cmdk-group-heading]]:py-0 [&_[cmdk-group-heading]]:font-sans [&_[cmdk-group-heading]]:text-caption [&_[cmdk-group-heading]]:font-medium [&_[cmdk-group-heading]]:tracking-normal [&_[cmdk-group-heading]]:text-muted-foreground [&_[cmdk-group-heading]]:normal-case [&+[cmdk-group]]:border-t [&+[cmdk-group]]:border-border";
export const KBD = "rounded-[4px] border border-input px-1 font-mono text-caption font-medium";

// The link blue is under 4.5:1 on the selected row's fill, so Add turns foreground there.
export const ITEM =
  "min-h-11 gap-3 px-2 py-1.5 data-[selected=true]:[&_.text-link]:text-foreground hover:[&_.text-link]:text-foreground";

export function Heading({ label, count }: { label: string; count?: number }) {
  return (
    <span className="flex w-full items-center justify-between gap-3">
      <span>{label}</span>
      {count === undefined ? null : (
        <span>
          {count} result{count === 1 ? "" : "s"}
        </span>
      )}
    </span>
  );
}
