import { useCallback, useEffect, useLayoutEffect, useRef, useState, type MouseEvent } from "react";
import { Outlet, useLocation } from "react-router";

import { QueueSocketProvider } from "@/routes/admin/queueSocket";
import { AddTitleModalHost } from "@/components/blocks/add-title-modal-host";
import { CommandPaletteHost } from "@/components/blocks/command-palette-host";
import { PhoneSearchContext } from "@/components/primitives/phone-search-context";
import { TabBar } from "@/components/shell/tab-bar";
import { Sidebar } from "@/routes/admin/shell/sidebar";
import { NAV_ITEMS, useNavBadges } from "@/routes/admin/shell/nav-items";
import { navSectionFor } from "@/routes/admin/shell/nav-section";
import { PHONE_GUTTER } from "@/routes/admin/shell/gutter";
import { TaskScreenContext } from "@/routes/admin/shell/task-screen";
import { portalPart, settingsPart } from "@/routes/parts";
import { useUiStore } from "@/store";
import { onceIdle } from "@/lib/lazyPart";
import { cn } from "@/lib/utils";

function useRouteFade(): boolean {
  const { pathname } = useLocation();
  const [pre, setPre] = useState(false);
  const first = useRef(true);
  useLayoutEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    setPre(true);
    const handle = requestAnimationFrame(() => setPre(false));
    return () => cancelAnimationFrame(handle);
  }, [pathname]);
  return pre;
}

function useCommandHotkey(toggle: () => void): void {
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key.toLowerCase() === "k" && (event.metaKey || event.ctrlKey)) {
        event.preventDefault();
        toggle();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [toggle]);
}

const MAIN_PADDING = "pt-2 lg:pt-8 lg:pr-[calc(32px+var(--inset-right))] lg:pb-8 lg:pl-8";
// A task screen's sticky action bar ends the page itself and pads for the home indicator.
const MAIN_BOTTOM_PADDING = {
  tabs: "pb-[calc(24px+var(--tab-bar-height)+var(--inset-bottom))]",
  task: "pb-0",
} as const;

function AdminTabBar() {
  const { pathname } = useLocation();
  const selected = navSectionFor(pathname, "phone");
  const badges = useNavBadges();
  return (
    <TabBar
      tabs={NAV_ITEMS.map(({ section, to, label, icon }) => ({
        to,
        label,
        icon,
        badge: badges[section] ?? 0,
        current: section === selected,
      }))}
    />
  );
}

/**
 * The signed-in operator's layout: the sidebar from `lg` (1024 px), the phone tab
 * bar below it, hidden on a task screen.
 */
export function AdminShell() {
  const setCommandPaletteOpen = useUiStore((s) => s.setCommandPaletteOpen);
  const toggleCommandPalette = useUiStore((s) => s.toggleCommandPalette);
  const contentPre = useRouteFade();
  const mainRef = useRef<HTMLElement>(null);
  const [taskScreen, setTaskScreen] = useState(false);
  // Stable, so the page headers reading it do not re-render with the shell.
  const openSearch = useCallback(() => setCommandPaletteOpen(true), [setCommandPaletteOpen]);

  useCommandHotkey(toggleCommandPalette);
  useEffect(
    () =>
      onceIdle(() => {
        void settingsPart.loadAhead();
        void portalPart.loadAhead();
      }),
    [],
  );

  // Focus <main> directly rather than following #main: settings pages read the hash as an anchor.
  const handleSkip = (event: MouseEvent<HTMLAnchorElement>) => {
    event.preventDefault();
    mainRef.current?.focus();
  };

  return (
    <QueueSocketProvider enabled>
      <a
        href="#main"
        onClick={handleSkip}
        className="sr-only rounded-md bg-background text-sm font-medium text-foreground focus:not-sr-only focus:fixed focus:top-3 focus:left-3 focus:z-50 focus:px-3 focus:py-2 focus:ring-2 focus:ring-ring focus:outline-none"
      >
        Skip to content
      </a>
      <div className="flex min-h-dvh">
        <Sidebar onSearch={openSearch} />
        <main
          id="main"
          ref={mainRef}
          tabIndex={-1}
          className={cn(
            "cd-main min-w-0 flex-1 focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset",
            PHONE_GUTTER,
            MAIN_PADDING,
            MAIN_BOTTOM_PADDING[taskScreen ? "task" : "tabs"],
            contentPre && "cd-main-pre",
          )}
        >
          <PhoneSearchContext.Provider value={openSearch}>
            <TaskScreenContext.Provider value={setTaskScreen}>
              <Outlet />
            </TaskScreenContext.Provider>
          </PhoneSearchContext.Provider>
        </main>
        {taskScreen ? null : <AdminTabBar />}
      </div>
      <AddTitleModalHost />
      <CommandPaletteHost />
    </QueueSocketProvider>
  );
}
