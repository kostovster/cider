import { useQuery } from "@tanstack/react-query";
import { Disc3, Film, House, Inbox, Settings, Tv, type LucideIcon } from "lucide-react";

import { api } from "@/lib/api";
import { queryKeys } from "@/lib/queryKeys";
import { SETTINGS_ROOT } from "@/routes/admin/settings/sections";
import type { NavSection } from "@/routes/admin/shell/nav-section";

export interface NavItem {
  readonly section: NavSection;
  readonly to: string;
  readonly label: string;
  readonly icon: LucideIcon;
}

/** The sidebar's library items and the phone's tabs, in their drawn order. */
export const NAV_ITEMS: readonly NavItem[] = [
  { section: "home", to: "/admin", label: "Home", icon: House },
  { section: "movies", to: "/admin/movies", label: "Movies", icon: Film },
  { section: "series", to: "/admin/series", label: "Series", icon: Tv },
  { section: "music", to: "/admin/artists", label: "Music", icon: Disc3 },
  { section: "requests", to: "/admin/requests", label: "Requests", icon: Inbox },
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
