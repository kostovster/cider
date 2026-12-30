import { useLayout } from "@/hooks/useLayout";
import { BrowseRootsCard } from "@/routes/admin/settings/BrowseRootsCard";
import { CleanupCard, CleanupSummaryRow } from "@/routes/admin/settings/cleanup/CleanupCard";
import { RootFoldersGroup } from "@/routes/admin/settings/root-folders/RootFoldersGroup";
import { ScanCard, ScanSummary } from "@/routes/admin/settings/ScanCard";
import { SubtitlesCard, SubtitlesSummary } from "@/routes/admin/settings/subtitles/SubtitlesCard";

/**
 * Settings › Library: the root folders, the library scan, the subtitles, the
 * watched-media cleanup, then Advanced's browse roots. From `lg` each group is
 * summary rows whose forms open in place; below it the rows push their pages.
 */
export function MediaStorage() {
  const layout = useLayout();
  if (layout === "phone") {
    return (
      <div className="flex flex-col gap-7">
        <RootFoldersGroup />
        <ScanSummary />
        <SubtitlesSummary />
        <CleanupSummaryRow />
        <BrowseRootsCard />
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-8">
      <RootFoldersGroup />
      <ScanCard />
      <SubtitlesCard />
      <CleanupCard />
      <BrowseRootsCard />
    </div>
  );
}
