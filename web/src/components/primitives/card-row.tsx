import { useId } from "react";
import { Link } from "react-router";
import { ChevronRight, type LucideIcon } from "lucide-react";

import { CARD_SURFACE } from "@/components/primitives/card-surface";
import { cn } from "@/lib/utils";

/**
 * The phone's card that is one row to press: an icon, a title over its muted line and a
 * chevron. It is a link with `to` and a button with `onOpen`, named by its title and
 * described by its line.
 */
export function CardRow({
  icon: Icon,
  title,
  line,
  ...press
}: { icon: LucideIcon; title: string; line: string } & (
  { to: string; onOpen?: never } | { onOpen: () => void; to?: never }
)) {
  const titleId = useId();
  const lineId = useId();
  const row = {
    "aria-labelledby": titleId,
    "aria-describedby": lineId,
    className: cn(
      CARD_SURFACE,
      "grid min-h-16 w-full grid-cols-[32px_minmax(0,1fr)_auto] items-center gap-3 py-2.5 pr-2 pl-4 text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
    ),
    children: (
      <>
        <span className="grid size-[32px] place-items-center rounded-lg bg-secondary" aria-hidden>
          <Icon className="size-[18px]" />
        </span>
        <span className="min-w-0">
          <span id={titleId} className="block text-body-m font-medium">
            {title}
          </span>
          <span id={lineId} className="block text-small text-muted-foreground">
            {line}
          </span>
        </span>
        <span className="flex w-11 justify-center text-muted-foreground" aria-hidden>
          <ChevronRight className="size-5" />
        </span>
      </>
    ),
  };
  return press.to === undefined ? (
    <button type="button" onClick={press.onOpen} {...row} />
  ) : (
    <Link to={press.to} {...row} />
  );
}
