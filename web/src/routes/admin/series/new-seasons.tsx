import { useId } from "react";
import { useMutation, useQueryClient } from "@tanstack/react-query";

import { api, isUpstreamFailure, type SeriesDetailView } from "@/lib/api";
import { seasonName } from "@/lib/seasons";
import { invalidateLibrary } from "@/lib/ws";
import { RowError } from "@/components/primitives/row-error";
import { Switch } from "@/components/ui/switch";

const CHANGE_FAILED = "Couldn't change new seasons.";
const READ_FAILED = "Couldn't read this series from TMDB, so nothing changed. Try again.";

/** The New seasons switch of a running series, with what it does to the next season. */
export function NewSeasonsCard({
  seriesId,
  newSeasons,
}: {
  seriesId: number;
  newSeasons: NonNullable<SeriesDetailView["new_seasons"]>;
}) {
  const id = useId();
  const queryClient = useQueryClient();
  const toggle = useMutation({
    mutationFn: (monitored: boolean) => api.setNewSeasonsMonitored(seriesId, monitored),
    // Never rejects: a failed re-read shows in that query's own error state.
    onSuccess: () => void invalidateLibrary(queryClient, "tv"),
  });
  const { monitored } = newSeasons;
  const season = seasonName(newSeasons.season_number);
  const unread = isUpstreamFailure(toggle.error);
  return (
    <div className="mt-6 flex min-h-16 flex-col justify-center rounded-lg border border-border bg-card px-4 py-3 lg:shadow-card">
      <label className="flex items-center gap-3">
        <span className="min-w-0 flex-1">
          <span id={`${id}-name`} className="block text-body-m font-medium lg:text-body">
            New seasons
          </span>
          <span id={`${id}-caption`} className="block text-small text-muted-foreground">
            {monitored ? `${season} downloads when it airs` : `${season} won't download`}
          </span>
        </span>
        <Switch
          size="target"
          aria-labelledby={`${id}-name`}
          aria-describedby={`${id}-caption`}
          checked={monitored}
          disabled={toggle.isPending}
          onCheckedChange={(on) => toggle.mutate(on)}
        />
      </label>
      {toggle.isError ? (
        <RowError
          error={unread ? null : toggle.error}
          fallback={unread ? READ_FAILED : CHANGE_FAILED}
        />
      ) : null}
    </div>
  );
}
