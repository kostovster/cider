import { useQuery } from "@tanstack/react-query";
import { Disc3, Film, House, Inbox, Settings, Tv, type LucideIcon } from "lucide-react";

import { api } from "@/lib/api";
import { ADMIN_HOME, REQUESTS_PATH } from "@/lib/pages";
import { queryKeys } from "@/lib/queryKeys";
import { SETTINGS_ROOT } from "@/lib/settingsSections";
import { listPath } from "@/lib/titlePath";
import type { NavSection } from "@/routes/admin/shell/nav-section";

export interface NavItem {
  readonly section: NavSection;
  readonly to: string;
  readonly label: string;
  readonly icon: LucideIcon;
}

/** The sidebar's library items and the phone's tabs, in their drawn order. */
export const NAV_ITEMS: readonly NavItem[] = [
  { section: "home", to: ADMIN_HOME, label: "Home", icon: House },
  { section: "movies", to: listPath("movie"), label: "Movies", icon: Film },
  { section: "series", to: listPath("series"), label: "Series", icon: Tv },
  { section: "music", to: listPath("artist"), label: "Music", icon: Disc3 },
  { section: "requests", to: REQUESTS_PATH, label: "Requests", icon: Inbox },
];

export const SETTINGS_ITEM: NavItem = {
  section: "settings",
  to: SETTINGS_ROOT,
  label: "Settings",
  icon: Settings,
};

const PENDING_POLL_MS = 60_000;

function usePendingRequestCount(): number {
  const pending = useQuery({
    queryKey: queryKeys.adminRequests("pending"),
    queryFn: ({ signal }) => api.listRequests("pending", signal),
    refetchInterval: PENDING_POLL_MS,
  });
  return pending.data?.length ?? 0;
}

/** The count each navigation item carries; an item it leaves out, or a 0, shows none. */
export function useNavBadges(): Partial<Record<NavSection, number>> {
  return { requests: usePendingRequestCount() };
}
