import { http } from "msw";

import type { AdminRequestView, UserView } from "@/lib/api";
import { apiError, makeAdminRequestView, makeEpisodesReady } from "@/test/fixtures";
import { DAY_SECS, unixDaysFrom } from "@/test/mockups/measures";

// The R2-16 mockup's request queue, by status, and the users who asked.
export interface RequestsMockup {
  readonly users: UserView[];
  readonly pending: AdminRequestView[];
  readonly approved: AdminRequestView[];
  readonly completed: AdminRequestView[];
  readonly declined: AdminRequestView[];
}

const REQUEST_STATUSES = [
  "pending",
  "approved",
  "completed",
  "declined",
] as const satisfies readonly Exclude<keyof RequestsMockup, "users">[];

export type RequestListStatus = (typeof REQUEST_STATUSES)[number];

// Answers `GET /api/admin/requests` for each listed status; any other status gets a 400.
export function adminRequestsHandler(answer: (status: RequestListStatus) => Response) {
  return http.get("/api/admin/requests", ({ request }) => {
    const param = new URL(request.url).searchParams.get("status");
    const status = REQUEST_STATUSES.find((known) => known === param);
    return status === undefined ? apiError(400, "bad_request", "unknown status") : answer(status);
  });
}

const REQUEST_USERS: UserView[] = [
  {
    id: 1,
    username: "owner",
    role: "admin",
    auto_approve: true,
    api_key_count: 1,
    service_account: false,
  },
  {
    id: 2,
    username: "alex@example.com",
    role: "user",
    auto_approve: true,
    api_key_count: 0,
    service_account: false,
  },
  {
    id: 3,
    username: "sam@example.com",
    role: "user",
    auto_approve: false,
    api_key_count: 0,
    service_account: false,
  },
  {
    id: 4,
    username: "kim@example.com",
    role: "user",
    auto_approve: false,
    api_key_count: 0,
    service_account: false,
  },
];

const COMPLETED_MOCKUP = [
  ["movie", "Ali G: Who Iz I?", 2026, 2, 13, null],
  ["series", "MobLand", 2025, 3, 18, 2],
  ["series", "Alien: Earth", 2025, 4, 25, 1],
  ["series", "Avatar: The Last Airbender", 2024, 2, 32, 2],
  ["movie", "Sinners", 2025, 3, 40, null],
  ["movie", "Weapons", 2025, 4, 47, null],
  ["series", "Slow Horses", 2022, 2, 52, 5],
  ["movie", "The Long Walk", 2025, 3, 58, null],
  ["movie", "Bugonia", 2025, 4, 63, null],
  ["series", "Pluribus", 2025, 2, 70, 1],
  ["movie", "Frankenstein", 2025, 3, 77, null],
  ["movie", "Hamnet", 2025, 4, 84, null],
  ["series", "The Studio", 2025, 2, 91, 1],
  ["movie", "Marty Supreme", 2025, 3, 99, null],
  ["movie", "One Battle After Another", 2025, 4, 106, null],
  ["series", "Severance", 2022, 2, 118, 2],
  ["movie", "Train Dreams", 2025, 3, 125, null],
  ["movie", "Sentimental Value", 2025, 4, 133, null],
  ["series", "Task", 2025, 2, 140, 1],
  ["movie", "The Running Man", 2025, 3, 151, null],
  ["series", "Adolescence", 2025, 4, 162, 1],
] as const;

// The R2-16 mockup's requests at `now`: two waiting, six approved served out of their drawn order, 21 completed (12 movies, 9 series) and two declined.
export function makeRequestsMockup(now: Date): RequestsMockup {
  const nowSecs = Math.floor(now.getTime() / 1000);
  const iso = (days: number) => new Date((nowSecs + days * DAY_SECS) * 1000).toISOString();
  const request = (id: number, overrides: Partial<AdminRequestView>) =>
    makeAdminRequestView({
      id,
      poster_url: null,
      tmdb_id: 1000 + id,
      library_id: null,
      ...overrides,
    });
  const series = { kind: "series", tmdb_id: null } as const;
  const approved = (id: number, days: number, overrides: Partial<AdminRequestView>) =>
    request(id, {
      status: "approved",
      created_at: unixDaysFrom(now, -days - 1),
      decided_at: unixDaysFrom(now, -days),
      library_id: 100 + id,
      ...overrides,
    });
  return {
    users: REQUEST_USERS,
    pending: [
      request(1, {
        ...series,
        tvdb_id: 1,
        title: "The Altruists",
        year: 2026,
        requester_id: 3,
        created_at: nowSecs - 2 * 3600,
      }),
      request(2, {
        ...series,
        tvdb_id: 2,
        title: "Neuromancer",
        year: 2026,
        requester_id: 4,
        created_at: unixDaysFrom(now, -1),
      }),
    ],
    approved: [
      approved(8, 122, {
        title: "Untitled KPop Demon Hunters Sequel",
        year: now.getFullYear() + 3,
        requester_id: 4,
        progress: { kind: "waiting_for_release", release: null, on: null },
      }),
      approved(4, 16, {
        title: "Wildwood",
        year: 2026,
        requester_id: 2,
        progress: { kind: "downloading", progress: 0.62 },
      }),
      approved(7, 30, {
        title: "Street Fighter",
        year: now.getFullYear(),
        requester_id: 2,
        progress: { kind: "waiting_for_release", release: null, on: null },
      }),
      approved(3, 5, {
        title: "Klara and the Sun",
        year: 2026,
        requester_id: 3,
        progress: {
          kind: "searching",
          last_search_at: iso(-2),
          outcome: { reason: "no_results" },
        },
      }),
      approved(5, 3, {
        ...series,
        tvdb_id: 5,
        title: "Andor",
        year: 2022,
        requester_id: 4,
        progress: {
          kind: "episodes",
          ...makeEpisodesReady(12, 24),
          download_progress: null,
          complete_seasons: 1,
        },
      }),
      approved(6, 4, {
        title: "Wild Horse Nine",
        year: 2026,
        requester_id: 2,
        progress: { kind: "waiting_for_release", release: "digital", on: iso(18) },
      }),
    ],
    completed: COMPLETED_MOCKUP.map(([kind, title, year, requester, days, seasons], i) =>
      request(20 + i, {
        kind,
        ...(kind === "series" ? { tmdb_id: null, tvdb_id: 20 + i } : {}),
        title,
        year,
        requester_id: requester,
        status: "completed",
        created_at: unixDaysFrom(now, -days - 5),
        decided_at: unixDaysFrom(now, -days),
        library_id: 200 + i,
        progress:
          seasons === null
            ? { kind: "available", since: iso(-days) }
            : {
                kind: "episodes",
                ...makeEpisodesReady(8 * seasons, 8 * seasons),
                download_progress: null,
                complete_seasons: seasons,
              },
      }),
    ),
    declined: [
      request(50, {
        title: "Mufasa: The Lion King",
        year: 2024,
        requester_id: 3,
        status: "declined",
        created_at: unixDaysFrom(now, -10),
        decided_at: unixDaysFrom(now, -9),
        decline_reason: "We have it on another service",
      }),
      request(51, {
        ...series,
        tvdb_id: 51,
        title: "Big Mouth",
        year: 2017,
        requester_id: 4,
        status: "declined",
        created_at: unixDaysFrom(now, -21),
        decided_at: unixDaysFrom(now, -20),
      }),
    ],
  };
}
