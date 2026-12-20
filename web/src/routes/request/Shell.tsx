import { useRef, type MouseEvent, type RefObject } from "react";
import { Link, Outlet, useLocation, useNavigate } from "react-router";
import { Inbox, LogOut, Search, User, UserRound, type LucideIcon } from "lucide-react";

import { useOpenRequestCount, useRequestIdentity } from "@/hooks/useRequestPortal";
import { BrandMark } from "@/components/shell/brand-mark";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { PHONE_GUTTER } from "@/routes/admin/shell/gutter";
import { initialOf } from "@/lib/format";
import { cn } from "@/lib/utils";
import { usePortalLogout } from "@/routes/request/logout";

type PortalSection = "browse" | "requests" | "account";

interface PortalTab {
  readonly section: PortalSection;
  readonly to: string;
  readonly label: string;
  readonly icon: LucideIcon;
}

const TABS: readonly PortalTab[] = [
  { section: "browse", to: "/request/browse", label: "Browse", icon: Search },
  { section: "requests", to: "/request/me", label: "My requests", icon: Inbox },
  { section: "account", to: "/request/account", label: "Account", icon: UserRound },
];

// A title page is part of Browse.
function portalSectionFor(pathname: string): PortalSection | null {
  if (pathname.startsWith("/request/browse")) {
    return "browse";
  }
  if (pathname.startsWith("/request/me")) {
    return "requests";
  }
  if (pathname.startsWith("/request/account")) {
    return "account";
  }
  return null;
}

const TAB =
  "relative flex h-(--tab-bar-height) min-w-11 flex-1 flex-col items-center justify-center gap-1 text-caption font-medium text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none focus-visible:ring-inset aria-[current=page]:text-link";

const HEADER_LINK =
  "inline-flex h-9 items-center gap-2 rounded-md px-3 text-body font-medium text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none aria-[current=page]:bg-sidebar-accent aria-[current=page]:text-foreground";

function CountBadge({ count, className }: { count: number; className?: string }) {
  return (
    <span
      className={cn(
        "inline-grid h-4.5 min-w-4.5 place-items-center rounded-full bg-foreground px-1.25 text-caption font-semibold text-background",
        className,
      )}
    >
      {count}
    </span>
  );
}

function PortalTabBar({ selected, open }: { selected: PortalSection | null; open: number }) {
  return (
    <nav
      aria-label="Tabs"
      data-slot="tab-bar"
      data-visual-scope
      data-visual-part="shell"
      className="fixed inset-x-0 bottom-0 z-40 flex border-t border-sidebar-border bg-sidebar pr-(--inset-right) pb-(--inset-bottom) pl-(--inset-left) lg:hidden"
    >
      {TABS.map(({ section, to, label, icon: Icon }) => {
        const current = section === selected;
        const badge = section === "requests" ? open : 0;
        return (
          <Link key={section} to={to} aria-current={current ? "page" : undefined} className={TAB}>
            <Icon className="size-6" strokeWidth={2} aria-hidden />
            <span>{label}</span>
            {badge > 0 ? (
              <CountBadge count={badge} className="absolute top-1 left-[calc(50%+6px)]" />
            ) : null}
          </Link>
        );
      })}
    </nav>
  );
}

function AccountMenu({ username }: { username: string }) {
  const navigate = useNavigate();
  const { logOut, pending } = usePortalLogout();
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          aria-label="Account menu"
          className="-mr-1.5 grid size-11 cursor-pointer place-items-center rounded-full transition-colors hover:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none"
        >
          <span
            aria-hidden
            className="grid size-8 place-items-center rounded-full bg-secondary text-small font-semibold text-foreground"
          >
            {initialOf(username)}
          </span>
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-50">
        <DropdownMenuItem onSelect={() => navigate("/request/account")}>
          <User aria-hidden />
          Account
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem variant="destructive" disabled={pending} onSelect={logOut}>
          <LogOut aria-hidden />
          Log out
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function PortalHeader({
  selected,
  open,
  username,
}: {
  selected: PortalSection | null;
  open: number;
  username: string;
}) {
  return (
    <header
      data-visual-part="shell"
      className="sticky top-0 z-20 flex h-16 items-center gap-8 border-b border-sidebar-border bg-sidebar pr-[calc(32px+var(--inset-right))] pl-[calc(32px+var(--inset-left))] max-lg:hidden"
    >
      <Link
        to="/request/browse"
        aria-label="cider home"
        className="rounded-sm focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none"
      >
        <BrandMark />
      </Link>
      <nav aria-label="Primary" className="flex gap-1">
        {TABS.filter((tab) => tab.section !== "account").map(({ section, to, label }) => (
          <Link
            key={section}
            to={to}
            aria-current={section === selected ? "page" : undefined}
            className={HEADER_LINK}
          >
            {label}
            {section === "requests" && open > 0 ? (
              <CountBadge count={open} className="h-5 min-w-5 px-1.5" />
            ) : null}
          </Link>
        ))}
      </nav>
      <div className="flex-1" />
      <AccountMenu username={username} />
    </header>
  );
}

function SkipLink({ main }: { main: RefObject<HTMLElement | null> }) {
  // Focus <main> directly rather than following #main: settings pages read the hash as an anchor.
  const handleClick = (event: MouseEvent<HTMLAnchorElement>) => {
    event.preventDefault();
    main.current?.focus();
  };

  return (
    <a
      href="#main"
      onClick={handleClick}
      className="sr-only rounded-md bg-background text-sm font-medium text-foreground focus:not-sr-only focus:fixed focus:top-3 focus:left-3 focus:z-50 focus:px-3 focus:py-2 focus:ring-2 focus:ring-ring focus:outline-none"
    >
      Skip to content
    </a>
  );
}

// Signed out, only the not-found page and the identity check render here; the
// sign-in at /request is a page of its own.
function SignedOutShell() {
  const mainRef = useRef<HTMLElement>(null);
  return (
    <div className="flex min-h-dvh flex-col">
      <SkipLink main={mainRef} />
      <header className="sticky top-0 z-20 flex h-15 items-center gap-3.5 border-b border-border bg-[color-mix(in_oklab,var(--background)_82%,transparent)] pr-[calc(16px+var(--inset-right))] pl-[calc(16px+var(--inset-left))] backdrop-blur-[12px] sm:pr-[calc(24px+var(--inset-right))] sm:pl-[calc(24px+var(--inset-left))]">
        <Link to="/request/browse" aria-label="cider home">
          <BrandMark />
        </Link>
        <span className="text-[14px] text-muted-foreground">Request</span>
      </header>
      <main
        id="main"
        ref={mainRef}
        tabIndex={-1}
        className="flex-1 pr-(--inset-right) pl-(--inset-left) focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset"
      >
        <Outlet />
      </main>
    </div>
  );
}

function SignedInShell({ username }: { username: string }) {
  const { pathname } = useLocation();
  const selected = portalSectionFor(pathname);
  const open = useOpenRequestCount() ?? 0;
  const mainRef = useRef<HTMLElement>(null);

  return (
    <div className="flex min-h-dvh flex-col">
      <SkipLink main={mainRef} />
      <PortalHeader selected={selected} open={open} username={username} />
      <main
        id="main"
        ref={mainRef}
        tabIndex={-1}
        className={cn(
          "flex-1 pt-2 pb-[calc(24px+var(--tab-bar-height)+var(--inset-bottom))] focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset lg:pt-8 lg:pr-[calc(32px+var(--inset-right))] lg:pb-12 lg:pl-[calc(32px+var(--inset-left))]",
          PHONE_GUTTER,
        )}
      >
        <Outlet />
      </main>
      <PortalTabBar selected={selected} open={open} />
    </div>
  );
}

/**
 * The request portal's layout: for a signed-in requester a three-tab bar below
 * `lg` and a 64 px header from it; signed out, a header with the wordmark and a
 * "Request" label.
 */
export function RequestShell() {
  const { user } = useRequestIdentity();
  return user === undefined ? <SignedOutShell /> : <SignedInShell username={user.username} />;
}
