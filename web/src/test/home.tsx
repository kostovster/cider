import { act, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse, ws } from "msw";
import { expect } from "vitest";

import type { CalendarItemView, HomeView, QueueItemView, SetupStatusView } from "@/lib/api";
import { App } from "@/App";
import { dayWindow } from "@/lib/calendarDates";
import { makeCalendarTokenView, makeIdentity, makeSetupStatus } from "@/test/fixtures";
import { makeArrivedMockup, makeHomeMockup } from "@/test/mockups/home";
import { makeUpcomingMockup } from "@/test/mockups/upcoming";
import { renderWithProviders } from "@/test/render";
import { server } from "@/test/server";
import { Location } from "@/test/where";

const queueSocket = ws.link(/\/ws$/);

// The drawn today of the Upcoming mockup, Wed 11 Nov 2026, mid-morning.
export const homeToday = new Date(2026, 10, 11, 10, 0);

type Answer = CalendarItemView[] | (() => Response);

function answer(value: Answer): Response {
  return typeof value === "function" ? value() : HttpResponse.json(value);
}

// Serves every read Home makes, signed in: its conditions and what arrived (the Home mockup's), the calendar windows around homeToday (the Upcoming mockup's), one feed link and the first queue frame.
export function serveHome({
  home = { ...makeHomeMockup(), arrived: makeArrivedMockup(homeToday) },
  queue = [],
  calendar = makeUpcomingMockup(homeToday),
  setup = {},
}: {
  home?: HomeView | (() => Response);
  setup?: Partial<SetupStatusView>;
  queue?: QueueItemView[];
  calendar?: { past: Answer; next: Answer; after: Answer };
} = {}) {
  const windows = {
    past: dayWindow({ fromDays: -7, toDays: 0 }, homeToday),
    next: dayWindow({ fromDays: 0, toDays: 28 }, homeToday),
    after: dayWindow({ fromDays: 28, toDays: 56 }, homeToday),
  };
  const asked: string[] = [];
  const sockets: { send: (data: string) => void }[] = [];
  server.use(
    http.get("/api/me", () => HttpResponse.json(makeIdentity({ username: "owner" }))),
    http.get("/api/admin/requests", () => HttpResponse.json([])),
    http.get("/api/setup/status", () =>
      HttpResponse.json(makeSetupStatus({ completed_at: 1_700_000_000, ...setup })),
    ),
    http.get("/api/home", () => (typeof home === "function" ? home() : HttpResponse.json(home))),
    http.get("/api/calendar/tokens", () =>
      HttpResponse.json([makeCalendarTokenView({ name: "Family calendar" })]),
    ),
    http.get("/api/calendar", ({ request }) => {
      const query = new URL(request.url).searchParams;
      const window = Object.entries(windows).find(
        ([, w]) => w.start === query.get("start") && w.end === query.get("end"),
      )?.[0];
      asked.push(window ?? `unknown ${query.toString()}`);
      if (window === "past") return answer(calendar.past);
      if (window === "next") return answer(calendar.next);
      if (window === "after") return answer(calendar.after);
      return HttpResponse.json([]);
    }),
    queueSocket.addEventListener("connection", ({ client }) => {
      sockets.push(client);
      client.send(JSON.stringify({ type: "queue.update", payload: queue }));
    }),
  );
  return {
    asked,
    send: async (frame: object) => {
      await waitFor(() => expect(sockets).toHaveLength(1));
      act(() => sockets[0]?.send(JSON.stringify(frame)));
    },
  };
}

export function renderHome(path = "/admin") {
  return renderWithProviders(
    <>
      <App />
      <Location />
    </>,
    [path],
  );
}

export async function nextWeeks(): Promise<HTMLElement> {
  return screen.findByRole("region", { name: "Next 4 weeks" });
}

export async function needsYouRows(): Promise<HTMLElement[]> {
  return within(await screen.findByRole("list", { name: "Needs you" })).getAllByRole("link");
}

export async function libraryPanel(): Promise<HTMLElement> {
  return screen.findByRole("region", { name: "Library" });
}
