import { GROUP, GroupSkeleton, Heading, TitleRow } from "@/components/blocks/command-palette/parts";
import type { LibraryHit } from "@/components/blocks/command-palette/library-search";
import { ErrorState } from "@/components/primitives/error-state";
import { StatusChip } from "@/components/primitives/status-chip";
import { CommandGroup } from "@/components/ui/command";

// The light green word is under 4.5:1 on a selected row's fill, so the chip there brings its own.
const CHIP = "in-data-[selected=true]:bg-card in-[[cmdk-item]:hover]:bg-card";

/** The library's own titles; nothing while it has none under the words. */
export function LibraryGroup({
  hits,
  loading,
  failed,
  onRetry,
}: {
  hits: readonly (LibraryHit & { readonly run: () => void })[];
  loading: boolean;
  failed: boolean;
  onRetry: () => void;
}) {
  if (!loading && !failed && hits.length === 0) {
    return null;
  }
  return (
    <CommandGroup className={GROUP} heading={<Heading label="Library" />}>
      {failed ? (
        <ErrorState
          className="border-none"
          message="Couldn't search your library."
          onRetry={onRetry}
        />
      ) : loading ? (
        <GroupSkeleton />
      ) : (
        hits.map((hit) => (
          <TitleRow
            key={hit.value}
            value={hit.value}
            kind={hit.kind}
            imageUrl={hit.imageUrl}
            title={hit.title}
            caption={hit.caption}
            onSelect={hit.run}
          >
            {hit.chip ? <StatusChip status={hit.chip} className={CHIP} /> : null}
          </TitleRow>
        ))
      )}
    </CommandGroup>
  );
}
