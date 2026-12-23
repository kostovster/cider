import type { MouseEvent } from "react";
import { resolvePath, useNavigate } from "react-router";

import { usePreviousPath } from "@/components/primitives/trail-context";
import { isPlainClick } from "@/lib/plainClick";

/**
 * The click handler of a link that leads back to `to`: it returns to the page before this one
 * as it was left when that is the page `to` names, and otherwise lets the link open it.
 */
export function useBackTo(to: string): (event: MouseEvent<HTMLAnchorElement>) => void {
  const navigate = useNavigate();
  const returns = usePreviousPath() === resolvePath(to).pathname;
  return (event) => {
    if (returns && isPlainClick(event)) {
      event.preventDefault();
      void navigate(-1);
    }
  };
}
