import { useState } from "react";
import { useLocation } from "react-router";

/**
 * A disclosure's open state: open on a navigation to `#anchor`, each time, else as toggled from
 * `startOpen`.
 */
export function useOpenOnAnchor(
  anchor: string,
  { startOpen = false }: { startOpen?: boolean } = {},
): readonly [boolean, (open: boolean) => void] {
  const location = useLocation();
  const targeted = location.hash === `#${anchor}`;
  const [open, setOpen] = useState(targeted || startOpen);
  // Re-open on every navigation to this anchor, including a repeat of the same hash.
  const [seenKey, setSeenKey] = useState(location.key);
  if (seenKey !== location.key) {
    setSeenKey(location.key);
    if (targeted) {
      setOpen(true);
    }
  }
  return [open, setOpen];
}
