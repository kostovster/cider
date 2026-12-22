import { useState, type ReactNode } from "react";
import { useParams } from "react-router";
import type { UseMutationResult } from "@tanstack/react-query";
import { Play } from "lucide-react";

import { usePortalPlexLink } from "@/hooks/usePlexLink";
import {
  useCreateMovieRequest,
  useCreateSeriesRequest,
  useMovieDetail,
  useSeriesDetail,
} from "@/hooks/useRequestPortal";
import { useRequestedNotice } from "@/hooks/useRequestedNotice";
import { runtimeLabel } from "@/lib/movieMeta";
import { OPEN_IN_PLEX, plexAnchor, type PlexListing } from "@/lib/plexLink";
import {
  isConflict,
  isPortalOff,
  requestFailure,
  type MovieBrowseDetailView,
  type RequestView,
  type SeriesBrowseDetailView,
} from "@/lib/requestApi";
import {
  closedSeriesChip,
  episodesReadyChip,
  inCinemasChip,
  inCinemasSince,
  libraryChip,
  nextEpisodeText,
  nextReleaseText,
  portalChip,
  portalSeasonChip,
} from "@/lib/status";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Skeleton } from "@/components/ui/skeleton";
import { BackLink } from "@/components/primitives/back-link";
import { ErrorState } from "@/components/primitives/error-state";
import { PageTitle } from "@/components/primitives/page-title";
import { StatusChip } from "@/components/primitives/status-chip";
import { usePreviousPath } from "@/components/primitives/trail-context";
import { PortalOff } from "@/components/request/PortalOff";
import { DownloadBar, Poster } from "@/components/request/PosterFrame";
import { KIND_LABEL, type PortalKind } from "@/lib/portalKind";
import { SPECIALS, seasonName } from "@/lib/seasons";
import { formatCountOf } from "@/lib/format";
import { cn } from "@/lib/utils";

type SeasonState = SeriesBrowseDetailView["season_states"][number];

const SEASONS = { one: "season", many: "seasons" } as const;
const EPISODES = { one: "episode", many: "episodes" } as const;
const BROWSE = "/request/browse";
const MY_REQUESTS = "/request/me";

function TitleBack() {
  return usePreviousPath() === MY_REQUESTS ? (
    <BackLink label="My requests" to={MY_REQUESTS} />
  ) : (
    <BackLink label="Browse" to={BROWSE} />
  );
}

function DetailSkeleton() {
  return (
    <div className="mx-auto flex w-full max-w-286 gap-6" aria-busy="true">
      <Skeleton className="aspect-[2/3] w-[96px] shrink-0 self-start rounded-md lg:w-[200px]" />
      <div className="flex flex-1 flex-col gap-3">
        <Skeleton className="h-8 w-2/3" />
        <Skeleton className="h-24 w-full" />
      </div>
    </div>
  );
}

function DetailError({ error, retry }: { error: unknown; retry: () => void }) {
  return (
    <div className="mx-auto w-full max-w-3xl">
      <TitleBack />
      <div className="mt-4">
        {isPortalOff(error) ? (
          <PortalOff />
        ) : (
          <ErrorState
            title="Could not load this title"
            message="The title service did not answer. Try again in a moment."
            onRetry={retry}
          />
        )}
      </div>
    </div>
  );
}

// The phone breaks the facts onto a second line and leaves the genres out.
function TitleFacts({
  facts,
  more,
  genres,
}: {
  facts: readonly string[];
  more: readonly string[];
  genres: readonly string[];
}) {
  return (
    <p className="mt-1 text-small text-muted-foreground lg:text-body">
      {facts.join(" · ")}
      {more.length > 0 ? (
        <>
          <span className="max-lg:hidden"> · </span>
          <br className="lg:hidden" />
          {more.join(" · ")}
        </>
      ) : null}
      {genres.length > 0 ? <span className="max-lg:hidden"> · {genres.join(", ")}</span> : null}
    </p>
  );
}

function TitlePage({
  kind,
  title,
  posterUrl,
  facts,
  more,
  genres,
  overview,
  children,
  aside,
}: {
  kind: PortalKind;
  title: string;
  posterUrl: string | null | undefined;
  facts: readonly string[];
  more: readonly string[];
  genres: readonly string[];
  overview: string | null | undefined;
  children: ReactNode;
  aside?: ReactNode;
}) {
  return (
    <div className="mx-auto w-full max-w-3xl lg:max-w-286">
      <TitleBack />
      <div
        className={cn(
          "mt-1 grid grid-cols-[96px_minmax(0,1fr)] items-start gap-x-4 lg:mt-2 lg:grid-rows-[auto_1fr] lg:gap-x-8",
          aside ? "lg:grid-cols-[200px_minmax(0,1fr)_360px]" : "lg:grid-cols-[200px_minmax(0,1fr)]",
        )}
      >
        <Poster posterUrl={posterUrl} kind={kind} className="w-[96px] lg:row-span-2 lg:w-[200px]" />
        <div className="min-w-0">
          <PageTitle className="text-section break-words lg:text-page-title">{title}</PageTitle>
          <TitleFacts facts={facts} more={more} genres={genres} />
        </div>
        <div className="col-span-2 min-w-0 lg:col-span-1 lg:col-start-2">
          {overview ? (
            <p className="mt-4 max-w-140 text-body-m text-foreground">{overview}</p>
          ) : null}
          {children}
        </div>
        {aside ? (
          <div className="col-span-2 mt-6 min-w-0 lg:col-span-1 lg:col-start-3 lg:row-span-2 lg:row-start-1 lg:mt-0">
            {aside}
          </div>
        ) : null}
      </div>
    </div>
  );
}

// A request is what the caller did, so it leads, and the cinema date goes under it.
function MovieState({ movie }: { movie: MovieBrowseDetailView }) {
  const since = movie.only_in_cinemas_since;
  const requested = movie.state === "requested";
  const status = since === null || requested ? portalChip(movie) : inCinemasChip(since);
  const facts = [
    since !== null && requested ? inCinemasSince(since) : null,
    nextReleaseText(movie.next_release),
  ].filter((fact) => fact !== null);
  if (status === null && facts.length === 0) {
    return null;
  }
  return (
    <div className="flex flex-col gap-2">
      {status === null ? null : <StatusChip variant="line" status={status} className="text-body" />}
      {movie.state === "downloading" && movie.download_progress != null ? (
        <DownloadBar progress={movie.download_progress} className="max-w-60" />
      ) : null}
      {facts.length === 0 ? null : (
        <p className="text-small text-muted-foreground">{facts.join(" · ")}</p>
      )}
    </div>
  );
}

// What can be watched leads, and a download goes on under it; with nothing ready, its state.
function SeriesState({ series, closed }: { series: SeriesBrowseDetailView; closed: boolean }) {
  const ready = episodesReadyChip(series.episodes);
  const status = ready ?? (closed ? closedSeriesChip(series) : portalChip(series));
  if (status === null) {
    return null;
  }
  const next = series.episodes === null ? null : nextEpisodeText(series.episodes);
  const download = series.download_progress ?? null;
  const bar = download === null ? null : <DownloadBar progress={download} />;
  return (
    <div className="mt-6 flex max-w-60 flex-col gap-2">
      <StatusChip variant="line" status={status} className="text-body" />
      {ready === null ? bar : null}
      {next === null ? null : <p className="text-small text-muted-foreground">{next}</p>}
      {ready === null || bar === null ? null : (
        <>
          <StatusChip
            variant="line"
            status={libraryChip("downloading", { progress: download })}
            className="text-body"
          />
          {bar}
        </>
      )}
    </div>
  );
}

function RequestFailure({ message }: { message: string | null }) {
  return message === null ? null : (
    <p role="alert" className="mt-2 text-small text-status-failed">
      {message}
    </p>
  );
}

// The page stays, and reads the title again. A refusal is no failure to word: it says that the
// title changed since the page was read, which the page then shows.
function useAsk<Body>(create: UseMutationResult<RequestView, unknown, Body>, onAsked?: () => void) {
  const notify = useRequestedNotice();
  const [failure, setFailure] = useState<string | null>(null);
  const ask = async (body: Body) => {
    setFailure(null);
    try {
      notify(await create.mutateAsync(body));
      onAsked?.();
    } catch (err) {
      if (!isConflict(err)) {
        setFailure(requestFailure(err));
      }
    }
  };
  // Fire-and-forget is safe: ask reports every failure but a refusal, which the page shows.
  return { failure, pending: create.isPending, ask: (body: Body) => void ask(body) };
}

const REQUEST_BUTTON = "h-11 border border-transparent px-4 text-body-m font-medium max-lg:w-full";
// A page has one primary action, and what can still be asked for is what the visitor lacks.
function WatchInPlex({
  kind,
  listing,
  primary,
  className,
}: {
  kind: PortalKind;
  listing: PlexListing | null;
  primary: boolean;
  className?: string;
}) {
  return listing === null ? null : (
    <div className={className}>
      <Button
        asChild
        variant={primary ? "default" : "outline"}
        className={cn(REQUEST_BUTTON, !primary && "border-input")}
      >
        <a {...plexAnchor(listing, navigator)}>
          <Play />
          {OPEN_IN_PLEX[kind]}
        </a>
      </Button>
    </div>
  );
}

const SWITCH_BUTTON =
  "mt-1 h-11 px-0 text-body-m text-link hover:bg-transparent max-lg:w-full lg:mt-3 lg:h-auto lg:py-0 lg:text-small";

function MoviePage({ movie }: { movie: MovieBrowseDetailView }) {
  const { ask, pending, failure } = useAsk(useCreateMovieRequest());
  const listing = usePortalPlexLink("movie", movie.tmdb_id, movie.state === "have");
  const facts = [KIND_LABEL.movie, ...(movie.year != null ? [String(movie.year)] : [])];
  const runtime = movie.runtime_minutes != null ? [runtimeLabel(movie.runtime_minutes)] : [];

  return (
    <TitlePage
      kind="movie"
      title={movie.title}
      posterUrl={movie.poster_url}
      facts={facts}
      more={runtime}
      genres={movie.genres}
      overview={movie.overview}
    >
      <div className="mt-6 flex flex-col gap-4">
        <MovieState movie={movie} />
        <WatchInPlex kind="movie" listing={listing} primary={!movie.requestable} />
        {movie.requestable ? (
          <div>
            <Button
              className={REQUEST_BUTTON}
              onClick={() => ask({ tmdb_id: movie.tmdb_id })}
              disabled={pending}
            >
              {pending ? "Requesting…" : "Request movie"}
            </Button>
            <RequestFailure message={failure} />
          </div>
        ) : null}
      </div>
    </TitlePage>
  );
}

export function MovieDetail() {
  const params = useParams();
  const detail = useMovieDetail(Number(params.tmdbId));
  if (detail.isLoading) {
    return <DetailSkeleton />;
  }
  if (detail.error || detail.data === undefined) {
    return <DetailError error={detail.error} retry={() => void detail.refetch()} />;
  }
  return <MoviePage movie={detail.data} />;
}

function wholeSeriesLine(regular: readonly number[]): string {
  const first = regular[0];
  const last = regular[regular.length - 1];
  if (first === undefined || last === undefined) {
    return "Every season as it airs";
  }
  return first === last
    ? `${seasonName(first)}, plus new seasons`
    : `Seasons ${first} to ${last}, plus new seasons`;
}

function chooseLabel(chosen: readonly number[]): string {
  const [only, ...rest] = chosen;
  if (only === undefined) {
    return "Choose a season";
  }
  if (rest.length === 0) {
    return only === SPECIALS ? "Request the specials" : `Request season ${only}`;
  }
  return `Request ${formatCountOf(chosen.length, SEASONS)}`;
}

function SeasonRow({
  season,
  choosing,
  chosen,
  onToggle,
}: {
  season: SeasonState;
  choosing: boolean;
  chosen: boolean;
  onToggle: (number: number) => void;
}) {
  const note = portalSeasonChip(season);
  const next = note === null || season.episodes === null ? null : nextEpisodeText(season.episodes);
  const taken = !season.requestable;
  const text = (
    <>
      <span className="min-w-0">
        <span className="block text-body-m lg:text-body">{seasonName(season.number)}</span>
        {note ? <StatusChip variant="line" status={note} className="flex text-caption" /> : null}
        {next === null ? null : (
          <span className="block text-caption text-muted-foreground">{next}</span>
        )}
      </span>
      <span className="shrink-0 text-small text-muted-foreground">
        {formatCountOf(season.episode_count, EPISODES)}
      </span>
    </>
  );
  if (!choosing) {
    return (
      <li className="flex min-h-12 items-center justify-between gap-3 px-4 py-2 lg:min-h-11">
        {text}
      </li>
    );
  }
  const id = `season-${season.number}`;
  return (
    <li>
      <label
        htmlFor={id}
        className={cn(
          "flex min-h-12 items-center gap-3 px-4 py-2 lg:min-h-11",
          taken ? "cursor-not-allowed" : "cursor-pointer",
        )}
      >
        <Checkbox
          id={id}
          aria-label={seasonName(season.number)}
          checked={!taken && chosen}
          disabled={taken}
          onCheckedChange={() => onToggle(season.number)}
        />
        <span className="flex min-w-0 flex-1 items-center justify-between gap-3">{text}</span>
      </label>
    </li>
  );
}

function SeasonList({
  series,
  choosing,
  chosen,
  onToggle,
}: {
  series: SeriesBrowseDetailView;
  choosing: boolean;
  chosen: readonly number[];
  onToggle: (number: number) => void;
}) {
  // The specials are never part of a whole-series request, so they show only to be chosen.
  const seasons = [
    ...series.season_states.filter((s) => s.number !== SPECIALS),
    ...(choosing ? series.season_states.filter((s) => s.number === SPECIALS) : []),
  ];
  return (
    <section aria-labelledby="seasons-heading">
      <div className="mb-2 flex min-h-6 items-center justify-between lg:hidden">
        <h2 id="seasons-heading" className="text-small font-semibold text-muted-foreground">
          Seasons
        </h2>
      </div>
      <ul className="divide-y divide-border rounded-lg border border-border bg-card shadow-card">
        <li className="flex min-h-11 items-center justify-between gap-3 px-4 text-body max-lg:hidden">
          <span aria-hidden className="font-semibold">
            Seasons
          </span>
          <span className="text-small text-muted-foreground">
            {formatCountOf(series.episode_count, EPISODES)}
          </span>
        </li>
        {seasons.map((season) => (
          <SeasonRow
            key={season.number}
            season={season}
            choosing={choosing}
            chosen={chosen.includes(season.number)}
            onToggle={onToggle}
          />
        ))}
      </ul>
    </section>
  );
}

function WholeSeriesRequest({
  regular,
  pending,
  failure,
  onRequest,
  onChoose,
}: {
  regular: readonly number[];
  pending: boolean;
  failure: string | null;
  onRequest: () => void;
  onChoose: () => void;
}) {
  return (
    <div className="mt-4 lg:mt-6">
      <div className="flex flex-col gap-2 lg:flex-row lg:items-center lg:gap-4">
        <Button className={REQUEST_BUTTON} onClick={onRequest} disabled={pending}>
          {pending ? "Requesting…" : "Request series"}
        </Button>
        <span className="text-small text-muted-foreground max-lg:text-center">
          {wholeSeriesLine(regular)}
        </span>
      </div>
      <RequestFailure message={failure} />
      <Button variant="ghost" className={SWITCH_BUTTON} onClick={onChoose}>
        Choose seasons instead
      </Button>
    </div>
  );
}

function SeasonChoiceRequest({
  chosen,
  pending,
  failure,
  onRequest,
  onWholeSeries,
}: {
  chosen: readonly number[];
  pending: boolean;
  failure: string | null;
  onRequest: () => void;
  onWholeSeries: (() => void) | null;
}) {
  return (
    <div className="mt-4 lg:mt-6">
      <Button
        className={REQUEST_BUTTON}
        onClick={onRequest}
        disabled={pending || chosen.length === 0}
      >
        {pending ? "Requesting…" : chooseLabel(chosen)}
      </Button>
      <RequestFailure message={failure} />
      {onWholeSeries ? (
        <Button variant="ghost" className={SWITCH_BUTTON} onClick={onWholeSeries}>
          Request the whole series instead
        </Button>
      ) : null}
    </div>
  );
}

// How a series can be asked for: not at all (its state stands alone), whole, or by season.
type SeriesOffer = "state" | "whole" | "choose";

function isClosed(series: SeriesBrowseDetailView): boolean {
  const seasons = series.season_states;
  return !series.requestable || (seasons.length > 0 && seasons.every((s) => !s.requestable));
}

function offersWhole(series: SeriesBrowseDetailView): boolean {
  return (
    !isClosed(series) && series.season_states.every((s) => s.number === SPECIALS || s.requestable)
  );
}

function SeriesPage({ series }: { series: SeriesBrowseDetailView }) {
  const [choosing, setChoosing] = useState(false);
  const [picked, setPicked] = useState<number[] | null>(null);
  const handleWholeSeries = () => {
    setChoosing(false);
    setPicked(null);
  };
  const { ask, pending, failure } = useAsk(useCreateSeriesRequest(), handleWholeSeries);
  const watchable = series.episodes !== null && series.episodes.ready > 0;
  const listing = usePortalPlexLink("series", series.tvdb_id, watchable);

  const regular = series.season_states.filter((s) => s.number !== SPECIALS);
  const free = regular.filter((s) => s.requestable).map((s) => s.number);
  // A picked season can be taken since, by this ask or by someone else's.
  const open = series.season_states.filter((s) => s.requestable).map((s) => s.number);
  const chosen = (picked ?? free).filter((number) => open.includes(number));
  const wholeOffered = offersWhole(series);
  const offer: SeriesOffer = isClosed(series)
    ? "state"
    : choosing || !wholeOffered
      ? "choose"
      : "whole";

  const facts = [
    KIND_LABEL.series,
    ...(series.year != null ? [String(series.year)] : []),
    ...(series.network ? [series.network] : []),
  ];
  const seasons = series.season_count > 0 ? [formatCountOf(series.season_count, SEASONS)] : [];

  const handleToggle = (number: number) => {
    setPicked((prev) => {
      const base = prev ?? free;
      return base.includes(number)
        ? base.filter((n) => n !== number)
        : [...base, number].sort((a, b) => a - b);
    });
  };
  const handleRequest = (seasonPartial: number[]) =>
    ask({ tvdb_id: series.tvdb_id, season_partial: seasonPartial });

  const requestBlock = {
    state: null,
    whole: (
      <WholeSeriesRequest
        regular={regular.map((s) => s.number)}
        pending={pending}
        failure={failure}
        onRequest={() => handleRequest([])}
        onChoose={() => setChoosing(true)}
      />
    ),
    choose: (
      <SeasonChoiceRequest
        chosen={chosen}
        pending={pending}
        failure={failure}
        onRequest={() => handleRequest(chosen)}
        onWholeSeries={wholeOffered ? handleWholeSeries : null}
      />
    ),
  }[offer];

  return (
    <TitlePage
      kind="series"
      title={series.title}
      posterUrl={series.poster_url}
      facts={facts}
      more={seasons}
      genres={series.genres}
      overview={series.overview}
      aside={
        series.season_states.length > 0 ? (
          <SeasonList
            series={series}
            choosing={offer === "choose"}
            chosen={chosen}
            onToggle={handleToggle}
          />
        ) : undefined
      }
    >
      <SeriesState series={series} closed={offer === "state"} />
      <WatchInPlex kind="series" listing={listing} primary={offer === "state"} className="mt-4" />
      {requestBlock}
    </TitlePage>
  );
}

export function SeriesDetail() {
  const params = useParams();
  const detail = useSeriesDetail(Number(params.tvdbId));
  if (detail.isLoading) {
    return <DetailSkeleton />;
  }
  if (detail.error || detail.data === undefined) {
    return <DetailError error={detail.error} retry={() => void detail.refetch()} />;
  }
  return <SeriesPage series={detail.data} />;
}
