import { useEffect, useState } from "react";
import { useSearchParams } from "react-router";
import { Search } from "lucide-react";
import type { UseQueryResult } from "@tanstack/react-query";

import { useBrowseMovies, useBrowseSeries, useRequestIdentity } from "@/hooks/useRequestPortal";
import { useDebouncedValue } from "@/hooks/useDebouncedValue";
import { byMatch, inTurn, nameQuery } from "@/lib/names";
import { REQUESTS_PATH } from "@/lib/pages";
import { isPortalOff, type MovieCardView, type SeriesCardView } from "@/lib/requestApi";
import { portalChip } from "@/lib/status/portal";
import { portalTitlePath } from "@/lib/titlePath";
import { BackLink } from "@/components/primitives/back-link";
import { Heading } from "@/components/primitives/heading";
import { PageTitle } from "@/components/primitives/page-title";
import { Segment } from "@/components/primitives/segment";
import { ErrorState } from "@/components/primitives/error-state";
import { Skeleton } from "@/components/ui/skeleton";
import { PortalOff } from "@/components/request/PortalOff";
import { PosterFrame } from "@/components/request/PosterFrame";
import type { PortalKind } from "@/lib/portalKind";

const DEBOUNCE_MS = 300;

type BrowseKind = "all" | "movies" | "series";

const KIND_OPTIONS: readonly { value: BrowseKind; label: string }[] = [
  { value: "all", label: "All" },
  { value: "movies", label: "Movies" },
  { value: "series", label: "Series" },
];

function isBrowseKind(value: string | null): value is BrowseKind {
  return KIND_OPTIONS.some((option) => option.value === value);
}

type CardTitle = Pick<
  MovieCardView,
  "title" | "year" | "poster_url" | "state" | "requested_by_me" | "download_progress" | "episodes"
>;

interface Card {
  readonly key: string;
  readonly kind: PortalKind;
  readonly title: CardTitle;
  readonly to: string;
}

function movieCard(card: MovieCardView): Card {
  return {
    key: `movie-${card.tmdb_id}`,
    kind: "movie",
    title: card,
    to: portalTitlePath("movie", card.tmdb_id),
  };
}

function seriesCard(card: SeriesCardView): Card {
  return {
    key: `series-${card.tvdb_id}`,
    kind: "series",
    title: card,
    to: portalTitlePath("series", card.tvdb_id),
  };
}

// Fewer columns where enlarged text leaves a state's longest word no room.
const GRID =
  "grid grid-cols-3 gap-x-3 gap-y-4 @max-[16rem]:grid-cols-2 @max-[11rem]:grid-cols-1 sm:grid-cols-4 lg:grid-cols-6 lg:gap-6";

function GridSkeleton() {
  return (
    <div className={GRID} aria-busy="true">
      {Array.from({ length: 12 }, (_, i) => (
        <div key={i}>
          <Skeleton className="aspect-[2/3] w-full rounded-md" />
          <Skeleton className="mt-2 h-4 w-3/4" />
        </div>
      ))}
    </div>
  );
}

function ListError({ what, query }: { what: string; query: UseQueryResult<unknown, unknown> }) {
  return (
    <ErrorState
      title={`Could not load ${what}`}
      message="The title service did not answer. Try again in a moment."
      onRetry={() => void query.refetch()}
    />
  );
}

// The phone card drops the percent from Downloading; the bar on the poster shows it.
function CardFrame({ card }: { card: Card }) {
  const downloading = card.title.state === "downloading";
  return (
    <PosterFrame
      title={card.title.title}
      kind={card.kind}
      year={card.title.year}
      posterUrl={card.title.poster_url}
      status={portalChip(card.title)}
      phoneStatus={downloading ? portalChip({ ...card.title, download_progress: null }) : null}
      downloadProgress={downloading ? card.title.download_progress : null}
      to={card.to}
    />
  );
}

function CardGrid({ cards }: { cards: readonly Card[] }) {
  return (
    <ul className={GRID}>
      {cards.map((card) => (
        <li key={card.key} className="min-w-0">
          <CardFrame card={card} />
        </li>
      ))}
    </ul>
  );
}

function Results({
  kind,
  term,
  movies,
  series,
}: {
  kind: BrowseKind;
  term: string;
  movies: UseQueryResult<MovieCardView[], unknown>;
  series: UseQueryResult<SeriesCardView[], unknown>;
}) {
  const wantMovies = kind !== "series";
  const wantSeries = kind !== "movies";
  const loading = (wantMovies && movies.isLoading) || (wantSeries && series.isLoading);
  if (loading) {
    return <GridSkeleton />;
  }
  const movieCards = wantMovies ? (movies.data ?? []).map(movieCard) : [];
  const seriesCards = wantSeries ? (series.data ?? []).map(seriesCard) : [];
  const cards = byMatch(inTurn(movieCards, seriesCards), {
    query: nameQuery(term),
    nameOf: ({ title }) => ({ title: title.title }),
  });
  const movieError = wantMovies && movies.error != null;
  const seriesError = wantSeries && series.error != null;

  return (
    <div className="flex flex-col gap-4">
      {movieError ? <ListError what="movies" query={movies} /> : null}
      {seriesError ? <ListError what="series" query={series} /> : null}
      {cards.length > 0 ? (
        <CardGrid cards={cards} />
      ) : movieError || seriesError ? null : (
        <p className="py-8 text-center text-body-m text-muted-foreground">
          {term === "" ? "Nothing is trending right now." : `Nothing matched “${term}”.`}
        </p>
      )}
    </div>
  );
}

function SearchField({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  return (
    <label className="flex h-11 min-w-0 items-center gap-2 rounded-md border border-input bg-background px-3 focus-within:border-ring focus-within:ring-[3px] focus-within:ring-ring/50 lg:flex-1">
      <Search className="size-5 shrink-0 text-muted-foreground lg:size-4" aria-hidden />
      <input
        type="search"
        value={value}
        onChange={(event) => onChange(event.target.value)}
        placeholder="Search movies and series"
        aria-label="Search movies and series"
        className="h-6 w-full min-w-0 bg-transparent text-body-m outline-none placeholder:text-muted-foreground"
      />
    </label>
  );
}

function useBrowseQuery() {
  const [params, setParams] = useSearchParams();
  const kindParam = params.get("kind");
  const kind: BrowseKind = isBrowseKind(kindParam) ? kindParam : "all";
  const [draft, setDraft] = useState(params.get("q") ?? "");
  const term = useDebouncedValue(draft.trim(), DEBOUNCE_MS);

  useEffect(() => {
    setParams(
      (prev) => {
        const next = new URLSearchParams(prev);
        if (term === "") next.delete("q");
        else next.set("q", term);
        return next;
      },
      { replace: true },
    );
  }, [term, setParams]);

  const setKind = (next: BrowseKind) => {
    setParams(
      (prev) => {
        const out = new URLSearchParams(prev);
        if (next === "all") out.delete("kind");
        else out.set("kind", next);
        return out;
      },
      { replace: true },
    );
  };

  return { kind, setKind, draft, setDraft, term };
}

/** Search and trending titles, as movies, series or both, each with its one state. */
export function Browse() {
  const { kind, setKind, draft, setDraft, term } = useBrowseQuery();
  const movies = useBrowseMovies(term, kind !== "series");
  const series = useBrowseSeries(term, kind !== "movies");

  const { user } = useRequestIdentity();

  const title = (
    <>
      {user?.role === "admin" ? (
        <div className="flex lg:mb-4">
          <BackLink label="Requests" to={REQUESTS_PATH} />
        </div>
      ) : null}
      <div className="mt-1 flex min-h-13 items-center lg:mt-0 lg:min-h-0">
        <PageTitle className="lg:sr-only">Browse</PageTitle>
      </div>
    </>
  );
  if (isPortalOff(movies.error) || isPortalOff(series.error)) {
    return (
      <div className="mx-auto w-full max-w-3xl">
        {title}
        <PortalOff />
      </div>
    );
  }
  return (
    <div className="@container mx-auto w-full max-w-3xl lg:max-w-286">
      {title}
      <div className="flex flex-col gap-3 lg:mb-8 lg:flex-row lg:items-center lg:gap-4">
        <SearchField value={draft} onChange={setDraft} />
        <div className="max-lg:[&_button]:flex-1 max-lg:[&_button]:justify-center max-lg:[&>*]:flex max-lg:[&>*]:w-full">
          <Segment label="Show" options={KIND_OPTIONS} value={kind} onChange={setKind} />
        </div>
      </div>
      <div className="mt-6 mb-2 lg:mt-0 lg:mb-4">
        <Heading level={2} className="text-subsection">
          {term === "" ? "Trending this week" : `Results for “${term}”`}
        </Heading>
      </div>
      <Results kind={kind} term={term} movies={movies} series={series} />
    </div>
  );
}
