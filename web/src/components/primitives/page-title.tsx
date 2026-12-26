import { useEffect, useRef } from "react";

import { useArrival } from "@/components/primitives/trail-context";
import { usePageTitle } from "@/hooks/usePageTitle";
import type { OpenedPage } from "@/lib/trail";
import { cn } from "@/lib/utils";

// A page that is gone leaves the focus on the body, on <main>, which takes it from a tap on
// what cannot hold it, or on the navigation that was used; anything else took it on purpose.
function focusIsFree(): boolean {
  const active = document.activeElement;
  return (
    active === null ||
    active === document.body ||
    active.matches("main") ||
    active.closest("nav, aside") !== null
  );
}

function focusedLinkTo({ path, address }: OpenedPage): boolean {
  const others = ({ pathname, search, hash }: HTMLAnchorElement) =>
    Number(`${pathname}${search}${hash}` !== address);
  return [...document.querySelectorAll<HTMLAnchorElement>("main a[href]")]
    .filter((link) => link.pathname === path)
    .sort((a, b) => others(a) - others(b))
    .some((link) => {
      // A link of the layout that is not shown refuses the focus.
      link.focus({ preventScroll: true });
      return document.activeElement === link;
    });
}

/**
 * A page's one `<h1>`, which also names the browser tab, by `tab` where that differs. On an
 * opened page it takes the focus, unless something on the page holds it; back on a page that
 * was left by a link, that link takes it.
 */
export function PageTitle({
  children,
  tab,
  className,
}: {
  children: string;
  tab?: string;
  className?: string;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  const arrival = useArrival();
  usePageTitle(tab ?? children);

  useEffect(() => {
    if (arrival.left === null || !focusIsFree()) {
      return;
    }
    if (arrival.how !== "history" || !focusedLinkTo(arrival.left)) {
      heading.current?.focus({ preventScroll: true });
    }
  }, [arrival]);

  return (
    <h1
      ref={heading}
      tabIndex={-1}
      className={cn("text-page-title font-semibold wrap-break-word focus:outline-none", className)}
    >
      {children}
    </h1>
  );
}
