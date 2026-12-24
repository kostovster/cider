import { useRef, type MouseEvent, type ReactNode, type RefObject } from "react";
import { Link } from "react-router";

import { BrandMark } from "@/components/shell/brand-mark";
import { PORTAL_HOME } from "@/lib/pages";

export function SkipLink({ main }: { main: RefObject<HTMLElement | null> }) {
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

/**
 * The portal's layout while nobody is signed in: the identity check and the not-found page.
 * The sign-in at `/request` is a page of its own.
 */
export function SignedOutShell({ children }: { children: ReactNode }) {
  const mainRef = useRef<HTMLElement>(null);
  return (
    <div className="flex min-h-dvh flex-col">
      <SkipLink main={mainRef} />
      <header className="sticky top-0 z-20 flex h-15 items-center gap-3.5 border-b border-border bg-[color-mix(in_oklab,var(--background)_82%,transparent)] pr-[calc(16px+var(--inset-right))] pl-[calc(16px+var(--inset-left))] backdrop-blur-[12px] sm:pr-[calc(24px+var(--inset-right))] sm:pl-[calc(24px+var(--inset-left))]">
        <Link to={PORTAL_HOME} aria-label="cider home">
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
        {children}
      </main>
    </div>
  );
}
