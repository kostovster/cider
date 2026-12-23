import { useEffect, useMemo, useState, type ReactNode } from "react";
import { useSearchParams } from "react-router";
import { useMutation, useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { toast } from "sonner";
import { RefreshCw, Search, Tags, Trash2, Tv } from "lucide-react";

import {
  api,
  type EpisodeHistoryView,
  type EpisodeView,
  type QualityProfileView,
  type SeasonDetailView,
  type SeriesDetailView,
  type SeriesOwnedFilesView,
  type SeriesView,
} from "@/lib/api";
import { dotJoin, formatBytes, wholePercent } from "@/lib/format";
import { queries } from "@/lib/queries";
import { downloadProgressBySeries } from "@/lib/queueProgress";
import { queryKeys } from "@/lib/queryKeys";
import { broadcastWord, episodeRowId, episodesLabel, missingSentence } from "@/lib/seriesMeta";
import { TONE_TEXT } from "@/lib/status/chip";
import { notMonitored, seriesHolding } from "@/lib/status/library";
import { EPISODE_PARAM, listPath } from "@/lib/titlePath";
import { invalidateLibrary } from "@/lib/ws";
import { useDeleteTitle } from "@/hooks/useDeleteTitle";
import { useLayout, type Layout } from "@/hooks/useLayout";
import { useMinuteTick } from "@/hooks/useMinuteTick";
import { SEARCH_FAILED, useSearchMissing } from "@/hooks/useSearchMissing";
import {
  ActionAlerts,
  DetailHeader,
  DetailRoute,
  FindReleasesButton,
  HeaderMenu,
  PrimaryAction,
  ReadFailed,
  SectionHeading,
} from "@/components/blocks/detail-header";
import { HISTORY_SHOWN, HistoryFeed } from "@/components/blocks/history-feed";
import { QueryBand } from "@/components/blocks/query-band";
import { ReleasePickerDialog, type ReleaseTarget } from "@/components/blocks/release-picker";
import { SeriesAliasesDialog } from "@/components/blocks/series-aliases-dialog";
import { ContentContainer } from "@/components/primitives/content-container";
import { EmptyState } from "@/components/primitives/empty-state";
import { useArrival } from "@/components/primitives/trail-context";
import { DropdownMenuItem } from "@/components/ui/dropdown-menu";
import { Skeleton } from "@/components/ui/skeleton";
import { useQueueContext } from "@/routes/admin/queueSocket";
import { NewSeasonsCard } from "@/routes/admin/series/new-seasons";
import { SeasonSection } from "@/routes/admin/series/season-section";
import {
  comingWords,
  historyEntry,
  openSeasonId,
  pickerReplaces,
  pickerSubject,
  refreshMessage,
  seasonEpisodes,
  seasonOrder,
} from "@/routes/admin/series/series-state";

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
      back={{ label: "Back to series", to: listPath("series") }}
    >
      {(detail, id) => <SeriesPage key={id} detail={detail} />}
    </DetailRoute>
  );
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
  useMinuteTick();
  const [target, setTarget] = useState<ReleaseTarget | null>(null);
  const actions = useSeriesActions(series);
  const list = episodes.data ?? [];
  const linkedEpisodeId = Number(params.get(EPISODE_PARAM)) || null;
  const phone = layout === "phone";
  return (
    <ContentContainer>
      <SeriesHeader
        detail={detail}
        episodes={list}
        phone={phone}
        now={now}
        actions={actions}
        onFind={setTarget}
      />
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
        subject={pickerSubject({ series, seasons, episodes: list, target })}
        profileId={series.quality_profile_id}
        replaces={pickerReplaces({ seasons, episodes: list, target })}
        onClose={() => setTarget(null)}
      />
      {actions.dialog}
    </ContentContainer>
  );
}

function SeriesHeader({
  detail: { series, seasons },
  episodes,
  phone,
  now,
  actions,
  onFind,
}: {
  detail: SeriesDetailView;
  episodes: readonly EpisodeView[];
  phone: boolean;
  now: Date;
  actions: SeriesActions;
  onFind: (target: ReleaseTarget) => void;
}) {
  const owned = useQuery({
    queryKey: queryKeys.seriesOwnedFiles(series.id),
    queryFn: ({ signal }) => api.seriesOwnedFiles(series.id, signal),
  });
  const profiles = useQuery(queries.qualityProfiles());
  // Read here and not in the page, so a frame leaves the seasons and their rows alone.
  const items = useQueueContext();
  const toCome = toComeParts({
    coming: comingWords(series, now),
    missing: missingSentence({ series, seasons, episodes }),
    progress: downloadProgressBySeries(items ?? []).get(series.id),
  });
  return (
    <DetailHeader
      art={{ shape: "poster", src: series.poster_url ?? null, alt: "", fallback: "tv" }}
      title={series.title}
      meta={<SeriesMeta series={series} profiles={profiles} phone={phone} />}
      state={{
        sentence: <HeldLine series={series} owned={owned} />,
        detail: toCome.length > 0 ? toCome : null,
      }}
      menu={<SeriesMenu actions={actions} />}
      actions={<SeriesActionRow series={series} actions={actions} phone={false} onFind={onFind} />}
      phoneActions={<SeriesActionRow series={series} actions={actions} phone onFind={onFind} />}
      alerts={<SeriesAlerts actions={actions} />}
      about={{ text: series.overview }}
      back={{ label: "Series", to: listPath("series") }}
      spacing="video"
    />
  );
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

function useSeriesActions(series: SeriesView) {
  const queryClient = useQueryClient();
  const search = useSearchMissing({ kind: "series", id: series.id, title: series.title });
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
      leaveFor: listPath("series"),
    });
  };
  return {
    search,
    refresh,
    handleDelete,
    openNames: () => setNaming(true),
    dialog,
  };
}

type SeriesActions = ReturnType<typeof useSeriesActions>;

function SeriesMenu({ actions }: { actions: SeriesActions }) {
  return (
    <HeaderMenu label="More actions">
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
    </HeaderMenu>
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
  const { search } = actions;
  return (
    <>
      {series.missing_episodes > 0 ? (
        <PrimaryAction
          phone={phone}
          icon={Search}
          label="Search missing"
          busy={search.isPending}
          onAct={() => search.mutate()}
        />
      ) : null}
      <FindReleasesButton phone={phone} onFind={() => onFind({ kind: "series", id: series.id })} />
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
