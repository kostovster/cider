import type { HomeView } from "@/lib/api";
import { dotJoin, formatCountOf } from "@/lib/format";

type Arrived = HomeView["arrived"];

/** One series that got episodes. */
export type ArrivedSeries = Arrived["series"][number];

function episodeCount({ episodes }: ArrivedSeries): number {
  return episodes.kind === "one" ? 1 : episodes.count;
}

function episodesOf(arrived: Arrived): number {
  return arrived.series.reduce((count, series) => count + episodeCount(series), 0);
}

/** The movies, episodes and albums that arrived, together. */
export function arrivedTotal(arrived: Arrived): number {
  return arrived.movies.length + episodesOf(arrived) + arrived.albums;
}

/** What arrived, by kind: "2 movies · 11 episodes · 42 albums", without a kind of which nothing came. */
export function arrivedLine(arrived: Arrived): string {
  const part = (count: number, one: string) =>
    count > 0 ? formatCountOf(count, { one, many: `${one}s` }) : null;
  return dotJoin([
    part(arrived.movies.length, "movie"),
    part(episodesOf(arrived), "episode"),
    part(arrived.albums, "album"),
  ]);
}
