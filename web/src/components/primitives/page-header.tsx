import type { ReactNode } from "react";
import { Link } from "react-router";
import { ChevronLeft } from "lucide-react";

import { Heading } from "@/components/primitives/heading";
import { PhoneSearchButton } from "@/components/primitives/phone-search";
import { cn } from "@/lib/utils";

export interface PageHeaderProps {
  title: string;
  /** Sets the title in the mono face, for a path. */
  mono?: boolean;
  /** The page this one was pushed from: a crumb from `lg`, a back link above the title below it. */
  back?: { label: string; to: string };
  description?: ReactNode;
  actions?: ReactNode;
  phoneActions?: ReactNode;
}

/**
 * A route's one `<h1>`, the line under it and the screen's actions. Below `lg`
 * the title sits in a 52 px row with `phoneActions` (44 px icon buttons) beside it,
 * after the search button unless the page has `back`, and `actions` show only when
 * a screen passes no `phoneActions`.
 */
export function PageHeader({
  title,
  mono = false,
  back,
  description,
  actions,
  phoneActions,
}: PageHeaderProps) {
  return (
    <header className="flex flex-wrap items-end gap-x-4 gap-y-3">
      {back ? (
        <div className="flex basis-full max-lg:-mb-3">
          <Link
            to={back.to}
            className="-ml-2 inline-flex h-11 items-center gap-0.5 rounded-sm pr-2 text-body-m text-link focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none lg:ml-0 lg:h-5 lg:gap-1 lg:pr-0 lg:text-small lg:text-muted-foreground"
          >
            <ChevronLeft className="size-6 lg:size-4" aria-hidden />
            {back.label}
          </Link>
        </div>
      ) : null}
      <div data-visual-part="shell" className="min-w-0 flex-1 basis-full lg:basis-0">
        <div className="mt-1 flex min-h-13 items-center gap-1 lg:mt-0 lg:min-h-0">
          <Heading
            level={1}
            className={cn("min-w-0 flex-1", mono && "font-mono font-medium tracking-normal")}
          >
            {title}
          </Heading>
          <div className="flex shrink-0 items-center gap-1 empty:hidden lg:hidden">
            {back ? null : <PhoneSearchButton />}
            {phoneActions}
          </div>
        </div>
        {description ? (
          <p className="text-body-m text-muted-foreground lg:mt-1">{description}</p>
        ) : null}
      </div>
      {actions ? (
        <div
          className={cn(
            "flex shrink-0 flex-wrap items-center gap-2",
            phoneActions !== undefined && "max-lg:hidden",
          )}
        >
          {actions}
        </div>
      ) : null}
    </header>
  );
}
