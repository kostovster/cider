import type { AcquisitionStatusView, MovieView, RootFolderView } from "@/lib/api";
import type { components } from "@/types/api.gen";
import { makeAcquisitionStatus, makeMovie, ROOT_FOLDER } from "@/test/fixtures";
import { GB } from "@/test/mockups/measures";

type Schemas = components["schemas"];

// Local noon `days` from `now`, so a drawn day ("3 Dec") reads the same all day.
function dayFrom(now: Date, days: number): string {
  const day = new Date(now.getFullYear(), now.getMonth(), now.getDate() + days, 12);
  return day.toISOString();
}

// `now`'s day at a drawn clock time.
function clockOn(now: Date, hours: number, minutes: number, days = 0): string {
  return new Date(
    now.getFullYear(),
    now.getMonth(),
    now.getDate() + days,
    hours,
    minutes,
  ).toISOString();
}

function nothingFound(since: string): Schemas["LastSearchOutcomeView"] {
  return { since, season_pack: false, result: { reason: "no_results" } };
}

function awaiting(
  release: Schemas["AwaitedReleaseView"] | null,
  opensAt: string | null,
): Schemas["ReleaseGateView"] {
  return { release, opens_at: opensAt };
}

export const MOVIES_ROOT_FOLDER: RootFolderView = { ...ROOT_FOLDER, path: "/library/movies" };

// The R2-01 library at `now`: 23 movies, 12 monitored ones with no file (4 searched and missing, 8 not out yet), one unmonitored, in the drawn order of Date added.
export function makeMoviesMockup(now: Date): MovieView[] {
  const searched = clockOn(now, 10, 12);
  const missing = (title: string, daily: boolean): Partial<MovieView> => ({
    title,
    year: 2026,
    state: "missing",
    last_search_at: searched,
    last_outcome: nothingFound(searched),
    next_search_at: daily ? clockOn(now, 6, 0, 1) : clockOn(now, 14, 12),
    search_tier: daily ? "daily" : "regular",
  });
  const upcoming = (title: string, gate: Schemas["ReleaseGateView"]): Partial<MovieView> => ({
    title,
    year: 2026,
    state: "upcoming",
    release_gate: gate,
  });
  const filed = (title: string, year: number, quality: string, gb: number): Partial<MovieView> => ({
    title,
    year,
    state: "available",
    quality,
    size_bytes: Math.round(gb * GB),
  });
  const drawn: readonly (readonly [Partial<MovieView>, number])[] = [
    [upcoming("Wild Horse Nine", awaiting("digital", dayFrom(now, 17))), -19],
    [{ ...filed("Ali G: Who Iz I?", 2026, "WebDl1080p", 2.4), monitored: false }, -23],
    [filed("Harry Potter and the Deathly Hallows: Part 2", 2011, "BluRay1080p", 9.8), -28],
    [filed("Harry Potter and the Deathly Hallows: Part 1", 2010, "BluRay1080p", 10.4), -28],
    [filed("Harry Potter and the Order of the Phoenix", 2007, "BluRay1080p", 10.1), -28],
    [filed("Harry Potter and the Prisoner of Azkaban", 2004, "BluRay1080p", 10.7), -28],
    [filed("Harry Potter and the Chamber of Secrets", 2002, "BluRay1080p", 12.0), -28],
    [filed("Star Wars: The Rise of Skywalker", 2019, "BluRay1080p", 11.2), -31],
    [filed("Star Wars: The Last Jedi", 2017, "BluRay1080p", 12.4), -31],
    [filed("Star Wars: The Force Awakens", 2015, "BluRay1080p", 11.6), -31],
    [missing("Wildwood", false), -33],
    [missing("Klara and the Sun", false), -33],
    [filed("The Odyssey", 2026, "WebDl1080p", 6.3), -38],
    [filed("Harry Potter and the Philosopher's Stone", 2001, "BluRay1080p", 9.9), -40],
    [missing("Supergirl", true), -41],
    [missing("Disclosure Day", true), -42],
    [upcoming("Avatar Aang: The Last Airbender", awaiting("digital", dayFrom(now, 22))), -43],
    [upcoming("The Death of Robin Hood", awaiting("digital", dayFrom(now, 30))), -44],
    [upcoming("Masters of the Universe", awaiting("digital", dayFrom(now, 36))), -45],
    [upcoming("The Invite", awaiting("digital", dayFrom(now, 51))), -46],
    [upcoming("Primetime", awaiting("cinema", dayFrom(now, 4))), -47],
    [upcoming("Backrooms", awaiting(null, null)), -48],
    [upcoming("Toy Story 5", awaiting(null, null)), -49],
  ];
  return drawn.map(([view, addedDays], i) =>
    makeMovie({
      id: i + 1,
      tmdb_id: 900_000 + i,
      poster_url: null,
      digital_release_at: null,
      // Same-day additions keep the drawn order: a minute apart, newest first.
      added_at: new Date(Date.parse(dayFrom(now, addedDays)) - i * 60_000).toISOString(),
      ...view,
    }),
  );
}

export interface MoviePageMockup {
  readonly movie: MovieView;
  readonly acquisition: AcquisitionStatusView;
  readonly history: Schemas["MovieHistoryView"][];
}

const FLUX = "Wildwood.2026.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX";
const ETHEL = "Wildwood 2026 1080p WEB h264-ETHEL";
const STALLED = "stalled: no download progress within the stall TTL";

// R2-02 desktop at `now`: Wildwood, searched today at 10:12 with both releases it found blocklisted, next search 14:12, eight history events.
export function makeWildwoodMockup(now: Date): MoviePageMockup {
  const searched = clockOn(now, 10, 12);
  const movie = makeMovie({
    id: 11,
    tmdb_id: 1_084_242,
    imdb_id: "tt31193180",
    title: "Wildwood",
    year: 2026,
    genres: ["Animation", "Family"],
    runtime_minutes: 101,
    state: "missing",
    in_cinemas_at: dayFrom(now, -59),
    digital_release_at: dayFrom(now, -19),
    physical_release_at: dayFrom(now, 23),
    added_at: dayFrom(now, -33),
    last_search_at: searched,
    next_search_at: clockOn(now, 14, 12),
    search_tier: "regular",
    overview:
      "A young girl ventures into an enchanted forest to rescue her baby brother, who was carried off by a murder of crows.",
    last_outcome: {
      since: searched,
      season_pack: false,
      result: { reason: "all_blocklisted", candidates: 2 },
    },
  });
  const blocked = (id: number, release: string): Schemas["BlocklistedReleaseView"] => ({
    id,
    release_id: `rid-${id}`,
    release_title: release,
    reason: STALLED,
    indexer: "The Pirate Bay",
    blocklisted_at: Math.floor(Date.parse(dayFrom(now, -10)) / 1000) - id,
  });
  const event = (
    id: number,
    kind: string,
    detail: string,
    days: number,
  ): Schemas["MovieHistoryView"] => ({
    id,
    movie_id: movie.id,
    event: kind,
    detail,
    created_at: dayFrom(now, days),
  });
  return {
    movie,
    acquisition: makeAcquisitionStatus({
      verdict: "searching",
      last_search_at: searched,
      next_search_at: clockOn(now, 14, 12),
      search_tier: "regular",
      last_outcome: movie.last_outcome,
      blocklisted: [blocked(1, FLUX), blocked(2, ETHEL)],
      blocklisted_total: 2,
    }),
    history: [
      event(8, "failed", STALLED, -10),
      event(7, "grabbed", FLUX, -11),
      event(6, "failed", STALLED, -12),
      event(5, "grabbed", FLUX, -13),
      event(4, "failed", STALLED, -15),
      event(3, "grabbed", ETHEL, -16),
      event(2, "failed", STALLED, -17),
      event(1, "grabbed", ETHEL, -18),
    ],
  };
}

// R2-02 phone at `now`: Wild Horse Nine, waiting for its digital release in 17 days, never searched, no history.
export function makeWildHorseNineMockup(now: Date): MoviePageMockup {
  const movie = makeMovie({
    id: 1,
    tmdb_id: 1_100_782,
    imdb_id: "tt32041016",
    title: "Wild Horse Nine",
    year: 2026,
    genres: ["Comedy", "Thriller"],
    runtime_minutes: 117,
    state: "upcoming",
    in_cinemas_at: dayFrom(now, -65),
    digital_release_at: dayFrom(now, 17),
    physical_release_at: dayFrom(now, 36),
    added_at: dayFrom(now, -19),
    release_gate: awaiting("digital", dayFrom(now, 17)),
    overview:
      "Shortly before the 1973 Chilean coup, CIA agents Chris and Lee are dispatched from Santiago to Easter Island by their bureau chief, MJ. Amongst the island's statues they find a plot far stranger than the one they were sent to stop.",
  });
  return {
    movie,
    acquisition: makeAcquisitionStatus({
      verdict: "waiting",
      search_tier: null,
      gates: [{ kind: "waiting_for_release", ...awaiting("digital", dayFrom(now, 17)) }],
    }),
    history: [],
  };
}
