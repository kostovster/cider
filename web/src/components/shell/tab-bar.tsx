import type { MouseEvent } from "react";
import { Link, useLocation } from "react-router";
import type { LucideIcon } from "lucide-react";

import { isPlainClick } from "@/lib/plainClick";

export interface Tab {
  readonly to: string;
  readonly label: string;
  readonly icon: LucideIcon;
  /** The count the tab carries; a 0 shows none. */
  readonly badge: number;
  readonly current: boolean;
}

// The label, the icon and the count stop growing at 120 % text, so they stay inside the bar.
const TAB =
  "relative flex h-(--tab-bar-height) min-w-0 flex-1 flex-col items-center justify-center gap-1 text-[length:min(0.75rem,14.4px)] leading-[min(1rem,19.2px)] font-medium text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none focus-visible:ring-inset aria-[current=page]:text-link";
const BADGE =
  "absolute top-1 left-[calc(50%+6px)] inline-grid h-[min(1.125rem,21.6px)] min-w-[min(1.125rem,21.6px)] place-items-center rounded-full bg-foreground px-[5px] font-semibold text-background";

function scrollToTop(): void {
  const still = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  window.scrollTo({ top: 0, behavior: still ? "auto" : "smooth" });
}

/**
 * The phone navigation: tabs fixed to the bottom edge below `lg`, clear of the home indicator.
 * The tab of the very page shown scrolls it to its top and keeps its address; any other opens
 * its page.
 */
export function TabBar({ tabs }: { tabs: readonly Tab[] }) {
  const { pathname } = useLocation();
  const handleClick = (event: MouseEvent<HTMLAnchorElement>, to: string) => {
    if (to === pathname && isPlainClick(event)) {
      event.preventDefault();
      scrollToTop();
    }
  };
  return (
    <nav
      aria-label="Tabs"
      data-slot="tab-bar"
      data-visual-scope
      data-visual-part="shell"
      className="fixed inset-x-0 bottom-0 z-40 flex border-t border-sidebar-border bg-sidebar pr-(--inset-right) pb-(--inset-bottom) pl-(--inset-left) lg:hidden"
    >
      {tabs.map(({ to, label, icon: Icon, badge, current }) => (
        <Link
          key={to}
          to={to}
          aria-current={current ? "page" : undefined}
          onClick={(event) => handleClick(event, to)}
          className={TAB}
        >
          <Icon className="size-[min(1.5rem,29px)]" strokeWidth={2} aria-hidden />
          <span>{label}</span>
          {badge > 0 ? <span className={BADGE}>{badge}</span> : null}
        </Link>
      ))}
    </nav>
  );
}
