import { Link, useLocation } from "react-router";

import { NAV_ITEMS, useNavBadges } from "@/routes/admin/shell/nav-items";
import { navSectionFor } from "@/routes/admin/shell/nav-section";

const TAB =
  "relative flex h-(--tab-bar-height) min-w-11 flex-1 flex-col items-center justify-center gap-1 text-caption font-medium text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none focus-visible:ring-inset aria-[current=page]:text-link";

/** The phone navigation: five tabs fixed to the bottom edge, clear of the home indicator. */
export function TabBar() {
  const { pathname } = useLocation();
  const selected = navSectionFor(pathname, "phone");
  const badges = useNavBadges();

  return (
    <nav
      aria-label="Tabs"
      data-slot="tab-bar"
      data-visual-scope
      data-visual-part="shell"
      className="fixed inset-x-0 bottom-0 z-40 flex border-t border-sidebar-border bg-sidebar pr-(--inset-right) pb-(--inset-bottom) pl-(--inset-left) lg:hidden"
    >
      {NAV_ITEMS.map(({ section, to, label, icon: Icon }) => {
        const badge = badges[section] ?? 0;
        const current = section === selected;
        return (
          <Link key={section} to={to} aria-current={current ? "page" : undefined} className={TAB}>
            <Icon className="size-6" strokeWidth={2} aria-hidden />
            <span>{label}</span>
            {badge > 0 ? (
              <span className="absolute top-1 left-[calc(50%+6px)] inline-grid h-4.5 min-w-4.5 place-items-center rounded-full bg-foreground px-1.25 text-caption font-semibold text-background">
                {badge}
              </span>
            ) : null}
          </Link>
        );
      })}
    </nav>
  );
}
