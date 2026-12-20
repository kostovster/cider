import { useQuery } from "@tanstack/react-query";

import { api, type CalendarItemView } from "@/lib/api";
import { dayWindow, type DateWindow } from "@/lib/calendarDates";
import { queryKeys } from "@/lib/queryKeys";
import { keeps, UPCOMING_DAYS, type UpcomingLens } from "@/lib/upcoming";
import type { Lens } from "@/hooks/useLibraryList";

const PAST_DAYS = 7;

/** The list's chips: every release, or one kind. */
export const LENSES: readonly [
  Lens<CalendarItemView, UpcomingLens>,
  ...Lens<CalendarItemView, UpcomingLens>[],
] = [
  { value: "all", label: "All", keeps: (item) => keeps("all", item) },
  { value: "episodes", label: "Episodes", keeps: (item) => keeps("episodes", item) },
  { value: "movies", label: "Movies", keeps: (item) => keeps("movies", item) },
  { value: "albums", label: "Albums", keeps: (item) => keeps("albums", item) },
];

/** The list has no search field, so every item matches. */
export const MATCHES_ALL = () => true;

/** The three calendar windows, in whole local days from `now`'s day. */
export interface Windows {
  readonly now: Date;
  readonly past: DateWindow;
  readonly next: DateWindow;
  readonly after: DateWindow;
}

/** The last 7 days, today and the next 28, and the 28 after, around `now`. */
export function windowsAt(now: Date): Windows {
  return {
    now,
    past: dayWindow({ fromDays: -PAST_DAYS, toDays: 0 }, now),
    next: dayWindow({ fromDays: 0, toDays: UPCOMING_DAYS }, now),
    after: dayWindow({ fromDays: UPCOMING_DAYS, toDays: 2 * UPCOMING_DAYS }, now),
  };
}

/** One calendar window's read, under the `calendar` key every `library.update` refreshes. */
export function useCalendar(window: DateWindow) {
  return useQuery({
    queryKey: queryKeys.calendarEntries(window),
    queryFn: ({ signal }) => api.calendar(window, signal),
  });
}
