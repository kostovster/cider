import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Eye, EyeOff } from "lucide-react";

import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import { api } from "@/lib/api";
import type { TrackView } from "@/lib/api";
import { formatDayMonth } from "@/lib/format";
import { libraryChip } from "@/lib/status/library";
import { cn } from "@/lib/utils";
import { invalidateLibrary } from "@/lib/ws";

const OPTIONAL_TEXT = "Optional (not on the standard edition)";

/**
 * A track's served state; a track off the standard edition adds an eye toggle that
 * wants it again or leaves it optional, and a failed toggle says so under it.
 */
export function TrackStatusCell({
  artistId,
  albumId,
  editionJudgedAt,
  track,
}: {
  artistId: number;
  albumId: number;
  editionJudgedAt: string | null;
  track: TrackView;
}) {
  const extra = track.edition_extra ?? null;
  const optionalText =
    editionJudgedAt === null
      ? OPTIONAL_TEXT
      : `${OPTIONAL_TEXT} since ${formatDayMonth(editionJudgedAt)}`;
  return (
    <div className="flex min-w-0 items-center gap-1.5">
      {track.state === "optional" ? (
        <StatusChip
          variant="line"
          status={libraryChip("optional", { word: optionalText })}
          className="text-caption"
        />
      ) : (
        <StatusChip status={libraryChip(track.state)} />
      )}
      {extra === null ? null : (
        <TrackWantToggle
          artistId={artistId}
          albumId={albumId}
          track={track}
          wanted={extra === "wanted"}
        />
      )}
    </div>
  );
}

function TrackWantToggle({
  artistId,
  albumId,
  track,
  wanted,
}: {
  artistId: number;
  albumId: number;
  track: TrackView;
  wanted: boolean;
}) {
  const queryClient = useQueryClient();
  const toggle = useMutation({
    mutationFn: () => api.setTrackMonitored(artistId, albumId, track.id, !wanted),
    onSuccess: () => void invalidateLibrary(queryClient, "music"),
  });
  const Icon = wanted ? Eye : EyeOff;
  return (
    <span className="flex min-w-0 flex-col">
      <button
        type="button"
        onClick={() => toggle.mutate()}
        disabled={toggle.isPending}
        aria-label={`Toggle monitoring for track ${track.number}`}
        aria-pressed={wanted}
        className={cn(
          "inline-flex size-7 shrink-0 items-center justify-center rounded-md border border-transparent transition-colors hover:border-border hover:bg-secondary",
          wanted ? "text-foreground" : "text-muted-foreground",
        )}
      >
        <Icon width={15} height={15} strokeWidth={2} />
      </button>
      {toggle.isError ? <RowError error={toggle.error} fallback="Track update failed." /> : null}
    </span>
  );
}
