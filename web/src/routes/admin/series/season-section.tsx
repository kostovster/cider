import { useEffect, useRef, useState, type ReactNode } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronDown, ChevronRight, Trash2 } from "lucide-react";

import { api, type EpisodeFileView, type EpisodeView, type SeasonDetailView } from "@/lib/api";
import { FIND_RELEASES, FindReleasesIcon } from "@/lib/findReleases";
import { dotJoin, fileName, formatBytes, formatCount } from "@/lib/format";
import { qualityTierLabel } from "@/lib/movieMeta";
import { queryKeys } from "@/lib/queryKeys";
import { SPECIALS, seasonName } from "@/lib/seasons";
import {
  airDay,
  episodeCode,
  episodeNote,
  episodeRange,
  isWanted,
  removalWord,
} from "@/lib/seriesMeta";
import { BEST_QUALITY, episodeChip, isDeleted, TONE_TEXT } from "@/lib/status";
import { cn } from "@/lib/utils";
import { invalidateLibrary } from "@/lib/ws";
import { useDeleteFile } from "@/hooks/useDeleteFile";
import type { Layout } from "@/hooks/useLayout";
import { HEADER_ACTION } from "@/components/blocks/detail-header";
import type { ReleaseTarget } from "@/components/blocks/release-picker";
import { RowError } from "@/components/primitives/row-error";
import { StatusChip } from "@/components/primitives/status-chip";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";

const ICON_TARGET =
  "grid size-[44px] shrink-0 place-items-center rounded-md text-foreground hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none";
const EPISODE_GRID =
  "grid grid-cols-[28px_1fr_44px_44px] items-center gap-x-3 lg:grid-cols-[40px_1fr_112px_152px_80px_44px_44px]";

function useSeriesRefresh() {
  const queryClient = useQueryClient();
  return () => void invalidateLibrary(queryClient, "tv");
}

function seasonSummary({
  season,
  episodes,
  phone,
}: {
  season: SeasonDetailView;
  episodes: readonly EpisodeView[];
  phone: boolean;
}): { counts: string; wanted: number; pack: string | null; note: string | null } {
  const files = `${formatCount(season.downloaded_episodes)} of ${formatCount(season.total_episodes)}`;
  const deleted = episodes.filter(isDeleted).length;
  const toCome = episodes.filter((episode) => episode.state === "upcoming").length;
  const counts = dotJoin([
    phone ? files : `${files} with files`,
    deleted > 0 ? `${formatCount(deleted)} deleted` : null,
    toCome > 0 ? `${formatCount(toCome)} to come` : null,
  ]);
  const wanted = episodes.filter(isWanted).map((episode) => episode.number);
  return {
    counts,
    wanted: wanted.length,
    pack:
      season.pack_fallback && wanted.length > 0
        ? `${episodeRange(wanted)} found nothing twice · season pack next`
        : null,
    note: season.best_quality_reached ? BEST_QUALITY : null,
  };
}

function SeasonSummary({
  season,
  episodes,
  phone,
}: {
  season: SeasonDetailView;
  episodes: readonly EpisodeView[];
  phone: boolean;
}) {
  const { counts, wanted, pack, note } = seasonSummary({ season, episodes, phone });
  const wantedWord =
    wanted > 0 ? (
      <span className={cn("font-medium whitespace-nowrap", TONE_TEXT.missing)}>
        {formatCount(wanted)} wanted
      </span>
    ) : null;
  return (
    <>
      <span className="block text-small text-muted-foreground">
        {counts}
        {wantedWord ? <> · {wantedWord}</> : null}
        {pack && !phone ? <> · {pack}</> : null}
      </span>
      {pack && phone ? (
        <span className="block text-small text-muted-foreground">{pack}</span>
      ) : null}
      {note ? <span className="block text-small text-muted-foreground">{note}</span> : null}
    </>
  );
}

function SeasonHeader({
  seriesId,
  season,
  episodes,
  open,
  phone,
  onSearch,
}: {
  seriesId: number;
  season: SeasonDetailView;
  episodes: readonly EpisodeView[];
  open: boolean;
  phone: boolean;
  onSearch: (target: ReleaseTarget) => void;
}) {
  const refresh = useSeriesRefresh();
  const toggle = useMutation({
    mutationFn: (monitored: boolean) => api.setSeasonMonitored(seriesId, season.number, monitored),
    onSuccess: refresh,
  });
  const name = seasonName(season.number);
  const Chevron = open ? ChevronDown : ChevronRight;
  const handleSearch = () => onSearch({ kind: "season", seriesId, seasonNumber: season.number });
  const pack = season.pack_fallback;
  // The phone's pack header wraps its reason under the counts and keeps its controls on the
  // title line, as drawn.
  const align = pack && phone ? "items-start" : "items-center";
  return (
    <div>
      <div className={cn("flex gap-3 py-2 pr-1 lg:pr-2", open ? "min-h-15.75" : "min-h-16", align)}>
        <CollapsibleTrigger
          className={cn(
            "ml-1 flex min-h-11 min-w-0 flex-1 gap-3 rounded-md pl-3 text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset",
            align,
          )}
          aria-label={`${name}, ${open ? "collapse" : "expand"}`}
        >
          <Chevron
            className={cn("size-5 shrink-0 text-muted-foreground", pack && phone && "mt-0.5")}
            aria-hidden
          />
          <span className="min-w-0">
            <span className="block text-body-m font-semibold lg:text-body">{name}</span>
            <SeasonSummary season={season} episodes={episodes} phone={phone} />
          </span>
        </CollapsibleTrigger>
        {phone ? null : <span className="text-small text-muted-foreground">Monitor</span>}
        <Switch
          size="target"
          aria-label={`Monitor ${name.toLowerCase()}`}
          checked={season.monitored}
          disabled={toggle.isPending}
          onCheckedChange={(monitored) => toggle.mutate(monitored)}
        />
        {pack && !phone ? (
          <Button variant="outline" className={cn(HEADER_ACTION, "ml-1")} onClick={handleSearch}>
            <FindReleasesIcon aria-hidden />
            Find season pack
          </Button>
        ) : (
          <button
            type="button"
            aria-label={`${FIND_RELEASES} for ${season.number === SPECIALS ? "the specials" : name.toLowerCase()}`}
            onClick={handleSearch}
            className={ICON_TARGET}
          >
            <FindReleasesIcon className="size-5" aria-hidden />
          </button>
        )}
      </div>
      {toggle.isError ? (
        <div className="px-4 pb-2">
          <RowError error={toggle.error} fallback="Couldn't change whether it is monitored." />
        </div>
      ) : null}
    </div>
  );
}

function EpisodeFiles({ seriesId, episode }: { seriesId: number; episode: EpisodeView }) {
  const refresh = useSeriesRefresh();
  const { deleteFile, dialog } = useDeleteFile();
  const files = useQuery({
    queryKey: queryKeys.episodeFiles(seriesId, episode.id),
    queryFn: ({ signal }) => api.listEpisodeFiles(seriesId, episode.id, signal),
  });
  const onDelete = (file: EpisodeFileView) => {
    const siblings = file.episode_ids.length;
    return deleteFile({
      path: file.path,
      detail: `E${episode.number} · ${formatBytes(file.size_bytes)}`,
      ...(siblings > 1
        ? {
            note: `This file backs ${siblings} episodes, so deleting it removes it for all of them. The episodes stay in your library.`,
          }
        : {}),
      remove: (deleteFromDisk, blocklistRelease) =>
        api.deleteEpisodeFile(
          seriesId,
          episode.id,
          file.id,
          file.path,
          deleteFromDisk,
          blocklistRelease,
        ),
      refresh,
    });
  };
  if (files.isPending) {
    return <Skeleton className="my-2 h-10 rounded-md" />;
  }
  if (files.isError) {
    return <RowError error={files.error} fallback="Couldn't read this episode's files." />;
  }
  return (
    <ul className="flex flex-col py-1">
      {files.data.map((file) => (
        <li key={file.id} className="flex min-h-11 items-center gap-3">
          <span className="min-w-0 flex-1">
            <span className="block truncate font-mono text-small" title={file.path}>
              {fileName(file.path)}
            </span>
            <span className="block text-small text-muted-foreground">
              {dotJoin([
                file.quality ? qualityTierLabel(file.quality) : null,
                formatBytes(file.size_bytes),
                siblingsWord(file.episode_ids.length),
              ])}
            </span>
          </span>
          <button
            type="button"
            aria-label={`Delete ${fileName(file.path)}`}
            // deleteFile never rejects: a failed delete stays in its dialog.
            onClick={() => void onDelete(file)}
            className={ICON_TARGET}
          >
            <Trash2 className="size-5" aria-hidden />
          </button>
        </li>
      ))}
      {dialog}
    </ul>
  );
}

function siblingsWord(count: number): string | null {
  return count > 1 ? `backs ${count} episodes` : null;
}

function phoneLineParts(episode: EpisodeView, now: Date): ReactNode[] {
  const chip = episodeChip(episode);
  const words = [
    airDay(episode, now),
    episode.removal ? removalWord(episode.removal, now) : null,
    episode.seeks_better_copy ? "looking for a better copy" : null,
  ].filter((part): part is string => part !== null);
  return [
    // An unmonitored episode's line starts at its day, as drawn.
    chip.tone === "off" ? null : <StatusChip key="state" status={chip} variant="word" />,
    ...words,
    episode.size_bytes == null ? null : (
      <span key="size" className="font-mono">
        {formatBytes(episode.size_bytes)}
      </span>
    ),
  ]
    .filter((part) => part !== null)
    .flatMap((part, i) => (i === 0 ? [part] : [" · ", part]));
}

function EpisodeLine({ episode, now, phone }: { episode: EpisodeView; now: Date; phone: boolean }) {
  const line = phone ? phoneLineParts(episode, now) : episodeNote(episode, now);
  if (line === null || (Array.isArray(line) && line.length === 0)) {
    return null;
  }
  return (
    <span className="block truncate text-small text-muted-foreground @max-[20rem]:whitespace-normal">
      {line}
    </span>
  );
}

function EpisodeRow({
  seriesId,
  seasonNumber,
  episode,
  now,
  phone,
  linked,
  onSearch,
}: {
  seriesId: number;
  seasonNumber: number;
  episode: EpisodeView;
  now: Date;
  phone: boolean;
  linked: boolean;
  onSearch: (target: ReleaseTarget) => void;
}) {
  const refresh = useSeriesRefresh();
  const [filesOpen, setFilesOpen] = useState(false);
  const rowRef = useRef<HTMLLIElement>(null);
  useEffect(() => {
    if (linked) {
      rowRef.current?.scrollIntoView({ block: "center" });
    }
  }, [linked]);
  const toggle = useMutation({
    mutationFn: (monitored: boolean) => api.setEpisodeMonitored(seriesId, episode.id, monitored),
    onSuccess: refresh,
  });
  const handleSearch = () => onSearch({ kind: "episode", seriesId, episodeId: episode.id });
  const code = `E${episode.number}`;
  const day = airDay(episode, now);
  const upcoming = episode.state === "upcoming";
  const title = (
    <>
      <span className="block truncate text-body-m font-medium lg:text-body @max-[20rem]:line-clamp-2 @max-[20rem]:whitespace-normal">
        {episode.title ?? episodeCode(seasonNumber, episode.number)}
      </span>
      <EpisodeLine episode={episode} now={now} phone={phone} />
    </>
  );
  return (
    <li
      ref={rowRef}
      aria-current={linked ? "true" : undefined}
      className={cn("group/row @container border-t border-border pr-1 pl-4", linked && "bg-accent")}
    >
      <div className={cn(EPISODE_GRID, "min-h-15.75 py-1.5 group-last/row:min-h-16")}>
        <span className="text-small text-muted-foreground tabular-nums lg:text-body">
          {phone ? episode.number : code}
        </span>
        {episode.has_file ? (
          <button
            type="button"
            aria-expanded={filesOpen}
            aria-label={`${filesOpen ? "Hide" : "Show"} the files of ${code}`}
            onClick={() => setFilesOpen((open) => !open)}
            className="min-h-11 min-w-0 rounded-sm text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
          >
            {title}
          </button>
        ) : (
          <span className="min-w-0">{title}</span>
        )}
        {phone ? null : (
          <>
            <span
              className={cn("text-body tabular-nums", upcoming ? null : "text-muted-foreground")}
            >
              {day}
            </span>
            <span>
              <StatusChip status={episodeChip(episode)} />
            </span>
            <span
              className={cn(
                "text-right font-mono text-small tabular-nums",
                episode.size_bytes == null && "text-muted-foreground",
              )}
            >
              {episode.size_bytes == null ? "None" : formatBytes(episode.size_bytes)}
            </span>
          </>
        )}
        <Switch
          size="target"
          aria-label={`Monitor ${code}`}
          checked={episode.monitored}
          disabled={toggle.isPending}
          onCheckedChange={(monitored) => toggle.mutate(monitored)}
        />
        <button
          type="button"
          aria-label={`${FIND_RELEASES} for ${episodeCode(seasonNumber, episode.number)}`}
          onClick={handleSearch}
          className={ICON_TARGET}
        >
          <FindReleasesIcon className="size-5" aria-hidden />
        </button>
      </div>
      {toggle.isError ? (
        <div className="pb-2">
          <RowError error={toggle.error} fallback="Couldn't change whether it is monitored." />
        </div>
      ) : null}
      {filesOpen ? <EpisodeFiles seriesId={seriesId} episode={episode} /> : null}
    </li>
  );
}

function EpisodeHead() {
  return (
    <div
      className={cn(
        EPISODE_GRID,
        "min-h-9 border-t border-border pr-1 pl-4 text-caption font-medium text-muted-foreground max-lg:hidden",
      )}
      aria-hidden
    >
      <span>#</span>
      <span>Title</span>
      <span>Airs</span>
      <span>File</span>
      <span className="text-right">Size</span>
      <span className="col-span-2 text-center">Monitor · Find</span>
    </div>
  );
}

/**
 * One season as a collapsible card: its 64 px header (name, counts, monitor switch and
 * release list) over its 64 px episode rows. A season whose next search is a pack offers
 * Find season pack.
 */
export function SeasonSection({
  seriesId,
  season,
  episodes,
  defaultOpen,
  linkedEpisodeId,
  layout,
  now,
  onSearch,
}: {
  seriesId: number;
  season: SeasonDetailView;
  episodes: readonly EpisodeView[];
  defaultOpen: boolean;
  linkedEpisodeId: number | null;
  layout: Layout;
  now: Date;
  onSearch: (target: ReleaseTarget) => void;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const phone = layout === "phone";
  return (
    <Collapsible
      open={open}
      onOpenChange={setOpen}
      className="overflow-hidden border-y border-border bg-card max-lg:-mx-[16px] lg:rounded-lg lg:border-x lg:shadow-card"
    >
      <SeasonHeader
        seriesId={seriesId}
        season={season}
        episodes={episodes}
        open={open}
        phone={phone}
        onSearch={onSearch}
      />
      <CollapsibleContent>
        {episodes.length === 0 ? (
          <p className="border-t border-border px-4 py-3 text-body text-muted-foreground">
            This season has no episodes yet.
          </p>
        ) : (
          <>
            <EpisodeHead />
            <ul aria-label={seasonName(season.number)}>
              {episodes.map((episode) => (
                <EpisodeRow
                  key={episode.id}
                  seriesId={seriesId}
                  seasonNumber={season.number}
                  episode={episode}
                  now={now}
                  phone={phone}
                  linked={episode.id === linkedEpisodeId}
                  onSearch={onSearch}
                />
              ))}
            </ul>
          </>
        )}
      </CollapsibleContent>
    </Collapsible>
  );
}
