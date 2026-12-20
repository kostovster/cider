import { Search } from "lucide-react";
import { Link, useLocation } from "react-router";

import { useSettingsHealth } from "@/hooks/useHome";
import { BrandMark } from "@/components/shell/brand-mark";
import {
  NAV_ITEMS,
  SETTINGS_ITEM,
  useNavBadges,
  type NavItem,
} from "@/routes/admin/shell/nav-items";
import { navSectionFor } from "@/routes/admin/shell/nav-section";
import { UserBlock } from "@/routes/admin/shell/user-block";

function Badge({ count }: { count: number }) {
  return (
    <span className="ml-auto inline-grid h-5 min-w-5 place-items-center rounded-full bg-foreground px-1.5 text-caption font-semibold text-background">
      {count}
    </span>
  );
}

const ITEM =
  "flex h-9 shrink-0 items-center gap-3 rounded-md pr-2 pl-2.5 text-body font-medium text-sidebar-foreground transition-colors hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none aria-[current=page]:bg-sidebar-accent aria-[current=page]:text-sidebar-accent-foreground aria-[current=page]:[&>svg]:text-link";

function HealthDot({ label }: { label: string }) {
  return (
    <span className="ml-auto flex items-center">
      <span aria-hidden className="size-2 rounded-full bg-status-failed-dot" />
      <span className="sr-only">{`: ${label}`}</span>
    </span>
  );
}

function SidebarLink({
  item: { to, label, icon: Icon },
  selected,
  badge = 0,
  health = null,
}: {
  item: NavItem;
  selected: boolean;
  badge?: number;
  health?: string | null;
}) {
  return (
    <Link to={to} aria-current={selected ? "page" : undefined} className={ITEM}>
      <Icon className="size-4.5 shrink-0" strokeWidth={2} aria-hidden />
      <span>{label}</span>
      {badge > 0 ? <Badge count={badge} /> : null}
      {health ? <HealthDot label={health} /> : null}
    </Link>
  );
}

export const SIDEBAR_FRAME =
  "sticky top-0 hidden h-dvh w-(--sidebar-width) shrink-0 flex-col gap-1 border-r border-sidebar-border bg-sidebar py-3 pr-3 pl-[calc(12px+var(--inset-left))] lg:flex";

export interface SidebarProps {
  onSearch: () => void;
}

/**
 * The desktop navigation column: wordmark, search, the library items, Settings,
 * the user block.
 */
export function Sidebar({ onSearch }: SidebarProps) {
  const { pathname } = useLocation();
  const selected = navSectionFor(pathname, "desktop");
  const badges = useNavBadges();
  const settingsHealth = useSettingsHealth();

  return (
    <aside data-visual-part="shell" className={SIDEBAR_FRAME}>
      <div className="flex h-10 shrink-0 items-center px-2">
        <BrandMark />
      </div>
      <button
        type="button"
        onClick={onSearch}
        aria-label="Open search"
        className="mt-1 mb-3 flex h-9 shrink-0 items-center gap-2 rounded-md border border-input pr-2 pl-2.5 text-body text-sidebar-foreground transition-colors hover:text-sidebar-accent-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none"
      >
        <Search className="size-4 shrink-0" aria-hidden />
        <span>Search</span>
        <kbd className="ml-auto rounded-[4px] border border-input px-1 font-mono text-caption font-medium">
          ⌘K
        </kbd>
      </button>
      <nav aria-label="Primary" className="flex flex-1 flex-col gap-1">
        {NAV_ITEMS.map((item) => (
          <SidebarLink
            key={item.section}
            item={item}
            selected={item.section === selected}
            badge={badges[item.section] ?? 0}
          />
        ))}
        <div className="flex-1" />
        <SidebarLink
          item={SETTINGS_ITEM}
          selected={selected === "settings"}
          health={settingsHealth}
        />
      </nav>
      <UserBlock />
    </aside>
  );
}
