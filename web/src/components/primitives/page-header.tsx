import type { ReactNode } from "react";

import { BackLink } from "@/components/primitives/back-link";
import { PageTitle } from "@/components/primitives/page-title";
import { PhoneSearchButton } from "@/components/primitives/phone-search";
import { cn } from "@/lib/utils";

export interface PageHeaderProps {
  title: string;
  /** The page's name in the browser tab, where that is not the title. */
  tab?: string;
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
  tab = title,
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
          <BackLink {...back} />
        </div>
      ) : null}
      <div data-visual-part="shell" className="min-w-0 flex-1 basis-full lg:basis-0">
        <div className="mt-1 flex min-h-13 flex-wrap items-center gap-1 lg:mt-0 lg:min-h-0">
          <PageTitle
            tab={tab}
            // As wide as its longest word at least, so the buttons go under it before it breaks.
            className={cn("max-w-full flex-1", mono && "font-mono font-medium tracking-normal")}
          >
            {title}
          </PageTitle>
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
