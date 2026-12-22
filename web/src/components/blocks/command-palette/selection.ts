import { useRef, useState } from "react";

// cmdk selects its first row by itself whenever its own selection is empty.
const NO_ROW = "no-row";

/**
 * The palette's selected row: `lead` until a key or the pointer moves it, and again once `at`
 * changes. `menu` goes on the cmdk menu, `hand` on an element around it.
 */
export function useSelection({
  at,
  lead,
  values,
}: {
  at: string;
  lead: string | null;
  values: readonly string[];
}) {
  const [moved, setMoved] = useState<{ at: string; value: string } | null>(null);
  const [again, setAgain] = useState(false);
  const byHand = useRef(false);
  const selected = moved?.at === at && values.includes(moved.value) ? moved.value : lead;
  const begin = () => {
    byHand.current = true;
  };
  const end = () => {
    byHand.current = false;
  };
  return {
    selected,
    select: (value: string) => setMoved({ at, value }),
    menu: {
      // cmdk trims the value but reads a changed one anew.
      value: `${selected ?? NO_ROW}${again ? " " : ""}`,
      onValueChange: (value: string) => {
        if (byHand.current) {
          setMoved({ at, value });
        } else {
          // It moved by itself, as when its selected row goes: hand it our row again.
          setAgain(!again);
        }
      },
    },
    hand: {
      onKeyDownCapture: begin,
      onKeyDown: end,
      onPointerMoveCapture: begin,
      onPointerMove: end,
    },
  };
}
