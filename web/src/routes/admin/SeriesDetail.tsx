import { useEffect, useMemo, useState, type ReactNode } from "react";
import { useSearchParams } from "react-router";
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { toast } from "sonner";
import { Ellipsis, RefreshCw, Search, Tags, Trash2, Tv } from "lucide-react";

import {
  api,
  type EpisodeHistoryView,
  type EpisodeView,
  type QualityProfileView,
  type SeasonDetailView,
  type SeriesDetailView,
  type SeriesOwnedFilesView,
  type SeriesRefreshView,
  type SeriesView,
} from "@/lib/api";
import { failureLabel } from "@/lib/failure-reasons";
import { FIND_RELEASES, FindReleasesIcon } from "@/lib/findReleases";
import { dotJoin, formatBytes, wholePercent } from "@/lib/format";
import { queries } from "@/lib/queries";
import { downloadProgressBySeries } from "@/lib/queueProgress";
import { queryKeys } from "@/lib/queryKeys";
import {
  SEASON_PICK_REPLACES,
  SERIES_PICK_REPLACES,
  episodeReleasesSubject,
  pickReplaces,
} from "@/lib/releaseHeading";
import { SPECIALS, seasonName } from "@/lib/seasons";
import {
  airDay,
  broadcastWord,
  episodeCode,
  episodeRowId,
  episodesLabel,
  historyMeta,
  historyQualityLabel,
  isWanted,
  missingSentence,
} from "@/lib/seriesMeta";
import { notMonitored, seriesHolding, TONE_TEXT } from "@/lib/status";
import { EPISODE_PARAM } from "@/lib/titlePath";
import { invalidateLibrary } from "@/lib/ws";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { usePlexLink } from "@/hooks/usePlexLink";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import {
  ActionAlerts,
  DetailHeader,
  DetailRoute,
  HEADER_ICON,
  PHONE_HEADER_ICON,
  PrimaryAction,
  ReadFailed,
  SectionHeading,
} from "@/components/blocks/detail-header";
import { HISTORY_SHOWN, HistoryFeed, type HistoryEntry } from "@/components/blocks/history-feed";
import { PlexAndReleases } from "@/components/blocks/plex-button";
import { QueryBand } from "@/components/blocks/query-band";
import { ReleasePickerDialog, type ReleaseTarget } from "@/components/blocks/release-picker";
import { SeriesAliasesDialog } from "@/components/blocks/series-aliases-dialog";
import { ContentContainer } from "@/components/primitives/content-container";
import { EmptyState } from "@/components/primitives/empty-state";
import { useArrival } from "@/components/primitives/trail-context";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";
import { useQueueContext } from "@/routes/admin/queueSocket";
import { NewSeasonsCard } from "@/routes/admin/series/new-seasons";
import { SeasonSection } from "@/routes/admin/series/season-section";

/** The series page: its header, every season as a section (one open), and its history. */
export function SeriesDetail() {
  return (
    <DetailRoute
      read={(id) => ({
        queryKey: queryKeys.series(id),
        queryFn: ({ signal }) => api.getSeries(id, signal),
      })}
      shape="poster"
      noun="series"
      icon={Tv}
      back={{ label: "Back to series", to: "/admin/series" }}
    >
      {(detail, id) => <SeriesPage key={id} detail={detail} />}
    </DetailRoute>
  );
}

function seasonOrder(seasons: readonly SeasonDetailView[]): SeasonDetailView[] {
  const rank = (season: SeasonDetailView) => (season.number === SPECIALS ? -1 : season.number);
  return [...seasons].sort((a, b) => rank(b) - rank(a));
}

function SeriesPage({ detail }: { detail: SeriesDetailView }) {
  const { series, seasons } = detail;
  const layout = useLayout();
  const [params] = useSearchParams();
  const now = useMemo(() => new Date(), []);
  const episodes = useQuery({
    queryKey: queryKeys.seriesEpisodes(series.id),
    queryFn: ({ signal }) => api.listEpisodes(series.id, signal),
  });
  const history = useQuery({
    queryKey: queryKeys.seriesHistory(series.id),
    queryFn: ({ signal }) => api.seriesHistory(series.id, signal),
  });
  const owned = useQuery({
    queryKey: queryKeys.seriesOwnedFiles(series.id),
    queryFn: ({ signal }) => api.seriesOwnedFiles(series.id, signal),
  });
  const profiles = useQuery(queries.qualityProfiles());
  const { items } = useQueueContext();
  const progress = downloadProgressBySeries(items ?? []).get(series.id);
  const [target, setTarget] = useState<ReleaseTarget | null>(null);
  const actions = useSeriesActions(series);
  const list = episodes.data ?? [];
  const linkedEpisodeId = Number(params.get(EPISODE_PARAM)) || null;
  const phone = layout === "phone";
  const toCome = toComeParts({
    coming: comingWords(series, now),
    missing: missingSentence({ series, seasons, episodes: list }),
    progress,
  });
  return (
    <ContentContainer>
      <DetailHeader
        art={{ shape: "poster", src: series.poster_url ?? null, alt: "", fallback: "tv" }}
        title={series.title}
        meta={<SeriesMeta series={series} profiles={profiles} phone={phone} />}
        state={{
          sentence: <HeldLine series={series} owned={owned} />,
          detail: toCome.length > 0 ? toCome : null,
        }}
        actions={
          <SeriesActionRow series={series} actions={actions} phone={false} onFind={setTarget} />
        }
        phoneActions={
          <SeriesActionRow series={series} actions={actions} phone onFind={setTarget} />
        }
        back={{ label: "Series", to: "/admin/series" }}
        spacing="video"
      />
      <SeriesAlerts actions={actions} />
      {detail.new_seasons ? (
        <NewSeasonsCard seriesId={series.id} newSeasons={detail.new_seasons} />
      ) : null}
      <SectionHeading title="Seasons" count={seasons.length} spacing="video" />
      <Seasons
        series={series}
        seasons={seasons}
        episodes={episodes}
        linkedEpisodeId={linkedEpisodeId}
        layout={layout}
        now={now}
        onSearch={setTarget}
      />
      <SectionHeading title="History" spacing="video" />
      <SeriesHistory query={history} episodes={list} seasons={seasons} phone={phone} />
      <ReleasePickerDialog
        target={target}
        subject={pickerSubject(series, seasons, list, target)}
        profileId={series.quality_profile_id}
        replaces={pickerReplaces({ seasons, episodes: list, target })}
        onClose={() => setTarget(null)}
      />
      {actions.dialog}
    </ContentContainer>
  );
}

function comingWords(series: SeriesView, now: Date): string | null {
  const next = series.next_airing;
  const day = next ? airDay({ aired_at: next.at }, now) : null;
  if (next && day) {
    return `${episodeCode(next.season_number, next.episode_number)} airs ${day}`;
  }
  return series.announced_season === null
    ? null
    : `${seasonName(series.announced_season)} announced, no date yet`;
}

function toComeParts({
  coming,
  missing,
  progress,
}: {
  coming: string | null;
  missing: string | null;
  progress: number | undefined;
}): ReactNode[] {
  return [
    coming,
    missing === null ? null : (
      <span key="missing" className={TONE_TEXT.missing}>
        {missing}
      </span>
    ),
    progress === undefined ? null : `Downloading ${wholePercent(progress)}%`,
  ]
    .filter((part) => part !== null)
    .flatMap((part, i) => (i === 0 ? [part] : [" · ", part]));
}

function SeriesMeta({
  series,
  profiles,
  phone,
}: {
  series: SeriesView;
  profiles: UseQueryResult<QualityProfileView[]>;
  phone: boolean;
}) {
  const profile = profiles.data?.find((p) => p.id === series.quality_profile_id)?.name;
  const known = dotJoin([
    series.year ? String(series.year) : null,
    series.network,
    phone ? null : broadcastWord(series.status),
    profile,
    notMonitored(series),
  ]);
  if (!profiles.isError) {
    return known;
  }
  return (
    <>
      {known} · <ReadFailed error={profiles.error} fallback="Couldn't read the quality profile." />
    </>
  );
}

function HeldLine({
  series,
  owned,
}: {
  series: SeriesView;
  owned: UseQueryResult<SeriesOwnedFilesView>;
}) {
  const size = owned.data?.size_bytes ?? 0;
  const held = dotJoin([seriesHolding(series), size > 0 ? formatBytes(size) : null]);
  return (
    <>
      <span className="font-medium">{held}</span>
      {owned.isError ? (
        <>
          {" · "}
          <ReadFailed error={owned.error} fallback="Couldn't read the size of its files." />
        </>
      ) : null}
    </>
  );
}

function Seasons({
  series,
  seasons,
  episodes,
  linkedEpisodeId,
  layout,
  now,
  onSearch,
}: {
  series: SeriesView;
  seasons: readonly SeasonDetailView[];
  episodes: UseQueryResult<EpisodeView[]>;
  linkedEpisodeId: number | null;
  layout: Layout;
  now: Date;
  onSearch: (target: ReleaseTarget) => void;
}) {
  if (seasons.length === 0) {
    return (
      <EmptyState icon={Tv} title="No seasons" description="This series has no seasons yet." />
    );
  }
  const ordered = seasonOrder(seasons);
  return (
    <QueryBand
      query={episodes}
      loading={<Skeleton className="h-40 rounded-lg border border-border bg-card" />}
      title="Couldn't load episodes"
      fallbackMessage="Failed to load episodes."
    >
      {(data) => (
        <SeasonList
          series={series}
          ordered={ordered}
          episodes={data}
          linkedEpisodeId={linkedEpisodeId}
          layout={layout}
          now={now}
          onSearch={onSearch}
        />
      )}
    </QueryBand>
  );
}

function SeasonList({
  series,
  ordered,
  episodes,
  linkedEpisodeId,
  layout,
  now,
  onSearch,
}: {
  series: SeriesView;
  ordered: readonly SeasonDetailView[];
  episodes: readonly EpisodeView[];
  linkedEpisodeId: number | null;
  layout: Layout;
  now: Date;
  onSearch: (target: ReleaseTarget) => void;
}) {
  const openId = openSeasonId({ series, newestFirst: ordered, episodes, linkedEpisodeId });
  const arrival = useArrival();
  // Once for each opening: not for a season folded open again, nor on the way back.
  useEffect(() => {
    if (linkedEpisodeId !== null && arrival.how !== "history") {
      document.getElementById(episodeRowId(linkedEpisodeId))?.scrollIntoView({ block: "center" });
    }
  }, [linkedEpisodeId, arrival]);
  return (
    <div className="flex flex-col gap-4">
      {ordered.map((season) => (
        <SeasonSection
          key={season.id}
          seriesId={series.id}
          season={season}
          episodes={seasonEpisodes(episodes, season.id)}
          defaultOpen={season.id === openId}
          linkedEpisodeId={linkedEpisodeId}
          layout={layout}
          now={now}
          onSearch={onSearch}
        />
      ))}
    </div>
  );
}

function seasonEpisodes(episodes: readonly EpisodeView[], seasonId: number): EpisodeView[] {
  return episodes
    .filter((episode) => episode.season_id === seasonId)
    .sort((a, b) => a.number - b.number);
}

function openSeasonId({
  series,
  newestFirst,
  episodes,
  linkedEpisodeId,
}: {
  series: SeriesView;
  newestFirst: readonly SeasonDetailView[];
  episodes: readonly EpisodeView[];
  linkedEpisodeId: number | null;
}): number | undefined {
  const linked = episodes.find((episode) => episode.id === linkedEpisodeId)?.season_id;
  if (linked !== undefined) {
    return linked;
  }
  const wanted = new Set(episodes.filter(isWanted).map((episode) => episode.season_id));
  const open =
    newestFirst.find((season) => season.number === series.next_airing?.season_number) ??
    newestFirst.find((season) => wanted.has(season.id)) ??
    newestFirst.find((season) => season.downloaded_episodes > 0) ??
    newestFirst[0];
  return open?.id;
}

function pickerSubject(
  series: SeriesView,
  seasons: readonly SeasonDetailView[],
  episodes: readonly EpisodeView[],
  target: ReleaseTarget | null,
): string {
  if (target?.kind === "season") {
    return `${series.title} · ${seasonName(target.seasonNumber).toLowerCase()} packs`;
  }
  if (target?.kind === "episode") {
    const episode = episodes.find((e) => e.id === target.episodeId);
    const season = seasons.find((s) => s.id === episode?.season_id);
    if (episode && season) {
      return episodeReleasesSubject({ series, seasonNumber: season.number, episode });
    }
  }
  return series.title;
}

function pickerReplaces({
  seasons,
  episodes,
  target,
}: {
  seasons: readonly SeasonDetailView[];
  episodes: readonly EpisodeView[];
  target: ReleaseTarget | null;
}): string | undefined {
  if (target?.kind === "episode") {
    const episode = episodes.find((e) => e.id === target.episodeId);
    return episode?.has_file ? pickReplaces(episode.quality) : undefined;
  }
  if (target?.kind === "season") {
    const season = seasons.find((s) => s.number === target.seasonNumber);
    return season && season.downloaded_episodes > 0 ? SEASON_PICK_REPLACES : undefined;
  }
  return seasons.some((s) => s.downloaded_episodes > 0) ? SERIES_PICK_REPLACES : undefined;
}

const PHONE_HISTORY_SHOWN = 3;

function SeriesHistory({
  query,
  episodes,
  seasons,
  phone,
}: {
  query: UseQueryResult<EpisodeHistoryView[]>;
  episodes: readonly EpisodeView[];
  seasons: readonly SeasonDetailView[];
  phone: boolean;
}) {
  const episodesById = new Map(episodes.map((e): [number, EpisodeView] => [e.id, e]));
  const seasonsById = new Map(seasons.map((s): [number, SeasonDetailView] => [s.id, s]));
  const entries = (rows: readonly EpisodeHistoryView[]) =>
    rows.map((row) => historyEntry(row, { episodesById, seasonsById, phone }));
  const shown = phone ? PHONE_HISTORY_SHOWN : HISTORY_SHOWN;
  return (
    <QueryBand
      query={query}
      loading={<Skeleton className="h-24 rounded-lg" />}
      title="Couldn't load history"
      fallbackMessage="Failed to load history."
    >
      {(data) => (
        <HistoryFeed
          rows={entries(data)}
          empty="Grabs, imports and upgrades will appear here."
          shown={shown}
        />
      )}
    </QueryBand>
  );
}

// The phone row is the event and its episode code alone, as drawn.
function historyEntry(
  row: EpisodeHistoryView,
  {
    episodesById,
    seasonsById,
    phone,
  }: {
    episodesById: ReadonlyMap<number, EpisodeView>;
    seasonsById: ReadonlyMap<number, SeasonDetailView>;
    phone: boolean;
  },
): HistoryEntry {
  const meta = historyMeta(row.event);
  const episode = episodesById.get(row.episode_id);
  const season = episode ? seasonsById.get(episode.season_id) : undefined;
  const code = episode && season ? episodeCode(season.number, episode.number) : null;
  const heading = [meta.verb, code].filter(Boolean).join(" ");
  return {
    id: row.id,
    icon: meta.icon,
    iconClassName: meta.className,
    title: episode?.title && !phone ? `${heading} · ${episode.title}` : heading,
    release: phone ? null : (row.release_title ?? null),
    detail: phone
      ? null
      : row.error == null
        ? historyQualityLabel(row.quality)
        : failureLabel(row.error),
    at: row.created_at,
  };
}

function refreshMessage(result: SeriesRefreshView): string {
  const parts = [
    result.new_seasons > 0
      ? `${result.new_seasons} new season${result.new_seasons === 1 ? "" : "s"}`
      : null,
    result.new_episodes > 0
      ? `${result.new_episodes} new episode${result.new_episodes === 1 ? "" : "s"}`
      : null,
  ].filter((part): part is string => part !== null);
  return parts.length === 0 ? "Metadata refreshed" : `Metadata refreshed: ${parts.join(", ")}`;
}

function useSeriesActions(series: SeriesView) {
  const queryClient = useQueryClient();
  const search = useSearchMissing({ kind: "series", id: series.id, title: series.title });
  const plexListing = usePlexLink({
    kind: "series",
    id: series.id,
    onDisk: series.downloaded_episodes > 0,
  });
  const refresh = useMutation({
    mutationFn: () => api.refreshSeries(series.id),
    onSuccess: (result) => {
      toast.success(refreshMessage(result));
      void invalidateLibrary(queryClient, "tv");
    },
  });
  const { deleteTitle, dialog: deleteDialog } = useDeleteTitle();
  const [naming, setNaming] = useState(false);
  const dialog = (
    <>
      {deleteDialog}
      {naming ? <SeriesAliasesDialog series={series} onClose={() => setNaming(false)} /> : null}
    </>
  );
  const handleDelete = async () => {
    const total = series.total_episodes;
    await deleteTitle({
      name: series.title,
      kind: "series",
      id: series.id,
      leaving: `${series.title}, its ${episodesLabel(total)} and their history leave cider.`,
      remove: (deleteFiles) => api.deleteSeries(series.id, deleteFiles),
      leaveFor: "/admin/series",
    });
  };
  return {
    search,
    plexListing,
    refresh,
    handleDelete,
    openNames: () => setNaming(true),
    dialog,
  };
}

type SeriesActions = ReturnType<typeof useSeriesActions>;

function SeriesMenu({
  className,
  actions,
  onFind,
}: {
  className: string;
  actions: SeriesActions;
  // Only where the row draws no Find releases of its own.
  onFind?: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="outline" size="icon" className={className} aria-label="More actions">
          <Ellipsis />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {onFind === undefined ? null : (
          <DropdownMenuItem onSelect={onFind}>
            <FindReleasesIcon />
            {FIND_RELEASES}
          </DropdownMenuItem>
        )}
        <DropdownMenuItem
          onSelect={() => actions.refresh.mutate()}
          disabled={actions.refresh.isPending}
        >
          <RefreshCw />
          Refresh metadata
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={actions.openNames}>
          <Tags />
          Release names
        </DropdownMenuItem>
        {/* handleDelete never rejects: a failed delete stays in its dialog. */}
        <DropdownMenuItem variant="destructive" onSelect={() => void actions.handleDelete()}>
          <Trash2 />
          Delete series
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function SeriesActionRow({
  series,
  actions,
  phone,
  onFind,
}: {
  series: SeriesView;
  actions: SeriesActions;
  phone: boolean;
  onFind: (target: ReleaseTarget) => void;
}): ReactNode {
  const { search, plexListing } = actions;
  const missing = series.missing_episodes > 0;
  const handleFind = () => onFind({ kind: "series", id: series.id });
  return (
    <>
      {missing ? (
        <PrimaryAction
          phone={phone}
          icon={Search}
          label="Search missing"
          busy={search.isPending}
          onAct={() => search.mutate()}
        />
      ) : null}
      <PlexAndReleases
        phone={phone}
        kind="series"
        listing={plexListing}
        leads={!missing}
        onFind={handleFind}
      />
      <SeriesMenu
        className={phone ? PHONE_HEADER_ICON : HEADER_ICON}
        actions={actions}
        {...(phone && missing ? { onFind: handleFind } : {})}
      />
    </>
  );
}

function SeriesAlerts({ actions }: { actions: SeriesActions }) {
  const { search, refresh } = actions;
  return (
    <ActionAlerts
      alerts={[
        { mutation: search, fallback: SEARCH_FAILED },
        { mutation: refresh, fallback: "Couldn't refresh the metadata." },
      ]}
    />
  );
}
