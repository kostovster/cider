import type { UseQueryResult } from "@tanstack/react-query";

import { ProgressRow, Spinner } from "@/components/blocks/scan-panel";
import type { SubtitleSettingsView, SubtitlesView } from "@/lib/api";
import { MEDIA } from "@/lib/libraryMedia";
import { LoadFailed } from "@/routes/admin/settings/connection-rows";
import {
  TOOLS_MISSING,
  savedLeft,
  stageWords,
  workWords,
} from "@/routes/admin/settings/subtitles/subtitle-words";

/** Why cider cannot say how far the subtitles are, or make any, as a row of the card. */
export function WorkTrouble({ work }: { work: UseQueryResult<SubtitlesView> }) {
  if (work.data === undefined) {
    return work.error === null ? null : (
      <LoadFailed
        error={work.error}
        fallback="Couldn't read how far the subtitles are."
        // refetch never rejects; a failure lands in work.error again.
        onRetry={() => void work.refetch()}
      />
    );
  }
  return work.data.tools_missing ? (
    <p className="px-4 py-3 text-small text-status-failed">{TOOLS_MISSING}</p>
  ) : null;
}

function NowRow({ now }: { now: NonNullable<SubtitlesView["now"]> }) {
  const { word, progress } = stageWords(now.stage);
  return (
    <ProgressRow icon={MEDIA[now.media_type].icon} title={now.title} progress={progress}>
      <p className="mt-1.5 text-small text-muted-foreground">{word}</p>
    </ProgressRow>
  );
}

/** What the saved settings have cider do: how much is made and left, and the title in the making. */
export function WorkRows({
  saved,
  work,
}: {
  saved: SubtitleSettingsView;
  work: SubtitlesView | undefined;
}) {
  if (work === undefined || work.tools_missing || !saved.make_subtitles) {
    return null;
  }
  const left = savedLeft(saved, work);
  if (left === 0) {
    return null;
  }
  return (
    <>
      <div className="flex min-h-14 items-center gap-3 px-4 py-2.5 lg:min-h-16 lg:py-3">
        <span
          aria-hidden
          className="grid size-[32px] shrink-0 place-items-center rounded-md bg-secondary lg:size-9"
        >
          <Spinner className="size-5" />
        </span>
        <div className="min-w-0 flex-1">
          <p className="text-body font-medium">Making subtitles</p>
          <p className="text-small text-muted-foreground">{workWords(work, left)}</p>
        </div>
      </div>
      {work.now === null ? null : <NowRow now={work.now} />}
    </>
  );
}
