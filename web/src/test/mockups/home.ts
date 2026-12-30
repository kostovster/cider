import type { HomeView } from "@/lib/api";
import type { ArrivedSeries } from "@/lib/arrived";
import { makeHomeView } from "@/test/fixtures";
import { unixDaysFrom } from "@/test/mockups/measures";

// The drawn week: two movies, eleven episodes of four series and 30 albums.
export function makeArrivedMockup(now: Date): HomeView["arrived"] {
  const movie = (id: number, title: string) => ({
    id,
    title,
    poster_url: null,
    arrived_at: unixDaysFrom(now, -4),
  });
  const series = (id: number, title: string, episodes: ArrivedSeries["episodes"]) => ({
    id,
    title,
    poster_url: null,
    episodes,
  });
  return {
    movies: [movie(42, "Dune"), movie(43, "Dune: Part Two")],
    series: [
      series(52, "The Promised Land", { kind: "several", count: 8 }),
      series(13, "MobLand", { kind: "one", id: 13_210, season_number: 2, number: 10 }),
      series(12, "Tulsa King", { kind: "one", id: 12_410, season_number: 4, number: 10 }),
      series(47, "12 12 12", { kind: "one", id: 47_107, season_number: 1, number: 7 }),
    ],
    albums: 30,
  };
}

// Every condition but a silent client, the scan, a lost root folder and a setup gap at once: four Needs you rows and three Library lines.
export const HOME_MOCKUP_ATTENTION: HomeView["attention"] = {
  clients_not_answering: [],
  root_folders_unusable: [],
  setup_gaps: [],
  source_sitting_out: [
    {
      indexer_id: 4,
      name: "MixtapeTorrent",
      cause: "timed_out",
      since: 1_762_300_000,
      until: 1_762_307_200,
      timeouts_in_a_row: 12,
    },
  ],
  subtitles_not_answering: null,
  review_pending: {
    count: 5,
    labels: ["Mushroom Jazz", "Home", "Liquid Spirit", "Crème 2 la crème (Summertape)", "Older"],
    this_scan: 0,
    decided_since_scan: 12,
  },
  scan_waiting: null,
  grabs_stuck: {
    count: 3,
    clients: ["slskd"],
    kinds: ["album", "album", "album"],
    never_moved: true,
  },
  hardlinks_unavailable: [{ root_folder_id: 3, path: "/music", clients: ["qBittorrent"] }],
  movies_missing: { count: 12, in_cinemas: 5, waiting_for_release: 3 },
  albums_missing: { count: 194 },
  titles_got_nothing: { count: 37 },
};

export function makeHomeMockup(): HomeView {
  return makeHomeView({
    attention: HOME_MOCKUP_ATTENTION,
    settings_health: { failing_sources: 1, failing_clients: 0 },
  });
}
