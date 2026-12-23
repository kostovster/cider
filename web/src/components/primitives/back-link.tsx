import { Link } from "react-router";
import { ChevronLeft } from "lucide-react";

import { useBackTo } from "@/hooks/useBackTo";

/**
 * The way back at the top of a page: a muted crumb from `lg`, a 44 px link below it. It
 * returns to the page it names as it was left when this page was opened from there, and
 * otherwise opens that page.
 */
export function BackLink({ label, to }: { label: string; to: string }) {
  const goBack = useBackTo(to);
  return (
    <Link
      to={to}
      onClick={goBack}
      className="-ml-2 inline-flex h-11 min-w-0 items-center gap-0.5 rounded-sm pr-2 text-body-m text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none lg:ml-0 lg:h-5 lg:gap-1 lg:pr-0 lg:text-small lg:text-muted-foreground"
    >
      <ChevronLeft className="size-6 shrink-0 lg:size-4" aria-hidden />
      <span className="truncate">{label}</span>
    </Link>
  );
}
