import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useLocation, useNavigationType } from "react-router";

import { TrailContext } from "@/components/primitives/trail-context";
import { startTrail, walk } from "@/lib/trail";

/**
 * Keeps the trail of pages this tab walked. An opened page starts at its top, and one gone
 * back or forward to stands where it was left.
 */
export function TrailProvider({ children }: { children: ReactNode }) {
  const location = useLocation();
  const action = useNavigationType();
  const [trail, setTrail] = useState(() => startTrail(location));
  const walked = walk(trail, { action, place: location });
  if (walked !== trail) {
    setTrail(walked);
  }

  const { at, arrival } = walked;
  const anchored = location.hash !== "";
  const leftAt = useRef<number[]>([]);

  useLayoutEffect(() => {
    // The browser puts a page back where it was, but Chromium goes to the anchor its address
    // names instead, so such a page is put back here.
    window.history.scrollRestoration = anchored ? "manual" : "auto";
  }, [at, anchored]);

  useLayoutEffect(() => {
    if (arrival.how === "forward" && arrival.left !== null) {
      window.scrollTo(0, 0);
    } else if (arrival.how === "history" && window.history.scrollRestoration === "manual") {
      window.scrollTo(0, leftAt.current[at] ?? 0);
    }
  }, [at, arrival]);

  useLayoutEffect(() => {
    const note = () => {
      leftAt.current[at] = window.scrollY;
    };
    note();
    window.addEventListener("scroll", note, { passive: true });
    return () => window.removeEventListener("scroll", note);
  }, [at]);

  return <TrailContext.Provider value={walked}>{children}</TrailContext.Provider>;
}
