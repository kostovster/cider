import type { CalendarItem, CalendarItemView, EpisodeView, MovieView, SeriesView } from "@/lib/api";
import {
  makeCalendarAlbum,
  makeCalendarEntry,
  makeCalendarMovie,
  makeEpisodeView,
  makeMovie,
  makeSeriesView,
} from "@/test/fixtures";
import { localDay } from "@/test/mockups/measures";

export interface UpcomingMockup {
  // The last 7 days.
  readonly past: CalendarItemView[];
  // Today and the next 4 weeks.
  readonly next: CalendarItemView[];
  // The 4 weeks after.
  readonly after: CalendarItemView[];
}

const GIGABYTE = 1_000_000_000;

// The R3-20 mockup's data: its days are offsets from the drawn today, Wed 11 Nov.
export function makeUpcomingMockup(now: Date): UpcomingMockup {
  const at = (days: number) => localDay(now, { days });
  const southPark = makeSeriesView({
    id: 11,
    title: "South Park",
    network: "Comedy Central",
    last_search_at: localDay(now, { days: 0, hours: 9, minutes: 30 }),
  });
  const tulsaKing = makeSeriesView({ id: 12, title: "Tulsa King", network: "Paramount+" });
  const mobLand = makeSeriesView({ id: 13, title: "MobLand", network: "Paramount+" });
  const visionQuest = makeSeriesView({ id: 14, title: "VisionQuest", network: "Disney+" });
  const altruists = makeSeriesView({ id: 15, title: "The Altruists", network: "Netflix" });
  const bladeRunner = makeSeriesView({
    id: 16,
    title: "Blade Runner 2099",
    network: "Prime Video",
  });
  const episode = (
    series: SeriesView,
    {
      season,
      number,
      day,
      entry = {},
      ...rest
    }: Partial<EpisodeView> & {
      season: number;
      number: number;
      day: number;
      entry?: Partial<CalendarItem<"episode">>;
    },
  ) =>
    makeCalendarEntry({
      season_number: season,
      series,
      ...entry,
      episode: makeEpisodeView({
        id: series.id * 1_000 + season * 100 + number,
        series_id: series.id,
        number,
        title: null,
        aired_at: at(day),
        state: day < 0 ? "available" : "upcoming",
        ...rest,
      }),
    });
  const arrived = (bytes: number): Partial<EpisodeView> => ({ has_file: true, size_bytes: bytes });
  const drop = (series: SeriesView, day: number) =>
    Array.from({ length: 8 }, (_, i) =>
      episode(series, { season: 1, number: i + 1, day, entry: { season_episode_count: 8 } }),
    );
  const movie = (
    id: number,
    title: string,
    day: number,
    rest: Partial<CalendarItem<"movie">>,
    view: Partial<MovieView> = {},
  ) =>
    makeCalendarMovie({
      movie: makeMovie({ id, title, poster_url: null, state: "upcoming", ...view }),
      date: at(day),
      ...rest,
    });
  return {
    past: [
      movie(
        21,
        "Wild Horse Nine",
        -5,
        { release: "cinema", search: { kind: "open" } },
        { state: "missing", only_in_cinemas_since: at(-5) },
      ),
      episode(tulsaKing, {
        season: 4,
        number: 4,
        day: -5,
        title: "Square One",
        ...arrived(1.8 * GIGABYTE),
      }),
      episode(mobLand, {
        season: 2,
        number: 8,
        day: -5,
        title: "We Don’t Talk Anymore",
        ...arrived(3.2 * GIGABYTE),
      }),
      episode(visionQuest, {
        season: 1,
        number: 8,
        day: -1,
        title: "Forever",
        ...arrived(806_000_000),
      }),
    ],
    next: [
      episode(southPark, {
        season: 29,
        number: 5,
        day: 0,
        title: "We Be Clubbin’",
        state: "missing",
        entry: { last_search_at: localDay(now, { days: 0, hours: 8, minutes: 4 }) },
      }),
      episode(tulsaKing, { season: 4, number: 5, day: 2, title: "Dinosaurs" }),
      episode(mobLand, { season: 2, number: 9, day: 2, title: "Nervous Breakdown" }),
      movie(
        22,
        "The Odyssey",
        6,
        { release: "digital_and_physical", search: null },
        { state: "available" },
      ),
      ...drop(altruists, 8),
      movie(23, "The Hunger Games: Sunrise on the Reaping", 9, {
        release: "cinema",
        search: { kind: "on", release: "cinema", at: at(9) },
      }),
      episode(tulsaKing, { season: 4, number: 6, day: 9, title: "Racket Club" }),
      episode(mobLand, { season: 2, number: 10, day: 9 }),
      ...drop(bladeRunner, 14),
      episode(southPark, { season: 29, number: 6, day: 14 }),
      episode(tulsaKing, { season: 4, number: 7, day: 16, title: "Black Diamonds" }),
      makeCalendarAlbum({
        id: 31,
        title: "Sunrise Choir",
        release_type: "Album",
        artist_id: 9,
        artist_name: "Caribou",
        date: at(16),
        track_count: 10,
      }),
      episode(tulsaKing, { season: 4, number: 8, day: 23 }),
      makeCalendarAlbum({ id: 32, date: at(23) }),
      movie(24, "Clayface", 27, {
        release: "digital",
        search: { kind: "on", release: "digital", at: at(27) },
      }),
      movie(
        25,
        "Wildwood",
        27,
        { release: "digital", search: { kind: "open" } },
        {
          state: "missing",
          only_in_cinemas_since: at(-12),
          last_search_at: localDay(now, { days: 0, hours: 6, minutes: 30 }),
        },
      ),
    ],
    after: [
      episode(tulsaKing, { season: 4, number: 9, day: 30 }),
      episode(mobLand, { season: 2, number: 11, day: 30 }),
      episode(tulsaKing, { season: 4, number: 10, day: 37 }),
      episode(southPark, { season: 29, number: 7, day: 42 }),
    ],
  };
}
