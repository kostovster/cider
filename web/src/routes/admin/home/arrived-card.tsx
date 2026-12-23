import { useId } from "react";
import { Link } from "react-router";
import { ChevronRight, Clock } from "lucide-react";

import type { HomeView } from "@/lib/api";
import { arrivedLine, arrivedTotal, type ArrivedSeries } from "@/lib/arrived";
import { formatCount, formatUnixWeekdayDay, isToday } from "@/lib/format";
import { downloadsPath } from "@/lib/pages";
import { episodeCode } from "@/lib/seriesMeta";
import { titlePath } from "@/lib/titlePath";
import { cn } from "@/lib/utils";
import { useKeptSideScroll } from "@/hooks/useKeptSideScroll";
import type { Layout } from "@/hooks/useLayout";
import { Artwork } from "@/components/primitives/artwork";
import { CARD_SURFACE } from "@/components/primitives/card-surface";

const TITLE = "Arrived this week";

const FOCUS_RING = "focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none";

interface Tile {
  readonly key: string;
  readonly to: string;
  readonly title: string;
  readonly caption: string;
  readonly poster: string | null;
  readonly glyph: "film" | "tv";
}

function movieTile(movie: HomeView["arrived"]["movies"][number]): Tile {
  return {
    key: `movie-${movie.id}`,
    to: titlePath("movie", movie.id),
    title: movie.title,
    caption: isToday(movie.arrived_at) ? "Today" : formatUnixWeekdayDay(movie.arrived_at),
    poster: movie.poster_url,
    glyph: "film",
  };
}

function seriesTile({ id, title, poster_url, episodes }: ArrivedSeries): Tile {
  const lone = episodes.kind === "one";
  return {
    key: `series-${id}`,
    to: titlePath("series", id, lone ? { episode: episodes.id } : {}),
    title,
    caption: lone
      ? episodeCode(episodes.season_number, episodes.number)
      : `${formatCount(episodes.count)} episodes`,
    poster: poster_url,
    glyph: "tv",
  };
}

function PosterTile({ tile }: { tile: Tile }) {
  return (
    <li className="w-19 shrink-0 lg:w-22">
      <Link to={tile.to} className={cn("block rounded-md", FOCUS_RING)}>
        <Artwork
          thumb={{ shape: "poster", src: tile.poster, alt: "", fallback: tile.glyph }}
          size="w185"
          lazy
          className="aspect-2/3 w-full rounded-md bg-secondary"
          glyphClassName="size-6"
        />
        <span title={tile.title} className="mt-1 block truncate text-small font-medium">
          {tile.title}
        </span>{" "}
        <span className="block truncate text-caption text-muted-foreground">{tile.caption}</span>
      </Link>
    </li>
  );
}

function PosterRow({ tiles }: { tiles: readonly Tile[] }) {
  const row = useKeptSideScroll<HTMLUListElement>();
  return (
    <ul
      ref={row}
      aria-label={TITLE}
      className="-mt-1 flex [scrollbar-width:none] gap-3 overflow-x-auto px-4 pt-1 pb-4 lg:flex-wrap lg:overflow-visible"
    >
      {tiles.map((tile) => (
        <PosterTile key={tile.key} tile={tile} />
      ))}
    </ul>
  );
}

/**
 * What arrived this week: its counts, a link to the imported history, over the posters of
 * the movies, then of the series; nothing when nothing arrived.
 */
export function ArrivedCard({ arrived, layout }: { arrived: HomeView["arrived"]; layout: Layout }) {
  const titleId = useId();
  if (arrivedTotal(arrived) === 0) {
    return null;
  }
  const tiles = [...arrived.movies.map(movieTile), ...arrived.series.map(seriesTile)];
  return (
    <section aria-labelledby={titleId} className={CARD_SURFACE}>
      <Link
        to={downloadsPath({ part: "history", filter: "imported" })}
        className={cn(
          "flex min-h-14 items-center gap-3 rounded-[inherit] px-4 py-2 focus-visible:ring-inset max-lg:min-h-16 max-lg:py-2.5",
          FOCUS_RING,
        )}
      >
        {layout === "phone" ? (
          <span className="grid size-[32px] place-items-center rounded-lg bg-secondary" aria-hidden>
            <Clock className="size-[18px]" />
          </span>
        ) : null}
        <span className="min-w-0 flex-1">
          <span id={titleId} className="block text-body font-semibold max-lg:text-body-m">
            {TITLE}
          </span>{" "}
          <span className="block text-small text-muted-foreground">{arrivedLine(arrived)}</span>
        </span>
        <ChevronRight className="size-5 text-muted-foreground" aria-hidden />
      </Link>
      {tiles.length > 0 ? <PosterRow tiles={tiles} /> : null}
    </section>
  );
}
