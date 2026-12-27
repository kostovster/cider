import { useId, type ReactNode } from "react";
import { ChevronRight } from "lucide-react";

import { Button } from "@/components/ui/button";
import { useOpenOnAnchor } from "@/hooks/useOpenOnAnchor";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import type { SettingsAnchor } from "@/lib/settingsRegistry";
import { cn } from "@/lib/utils";

// A group is named by its visible `title` heading, or, when the child is a self-titled card (whose CardTitle is not a heading), by an invisible `label`.
type SettingsGroupName = { title: string; label?: never } | { title?: never; label: string };

export type SettingsGroupProps = SettingsGroupName & {
  /** Only a searchable anchor: a group the settings registry does not list fails to compile. */
  anchor: SettingsAnchor;
  description?: ReactNode;
  actions?: ReactNode;
  status?: ReactNode;
  /** Renders the body inside a collapsed "Advanced" disclosure. */
  advanced?: boolean;
  /** The rebuilt pages' heading, its description a caption under the title, the actions beside both. */
  drawn?: boolean;
  /** A count beside the title, from `lg`. */
  count?: number;
  children: ReactNode;
};

/**
 * One group on a settings page, addressable as `#anchor`. The id sits on the
 * outer section, which is always mounted, so an anchor link resolves even while
 * an advanced body is collapsed; `useAnchorHighlight` sets `data-highlighted`.
 */
export function SettingsGroup({
  anchor,
  title,
  label,
  description,
  actions,
  status,
  advanced = false,
  drawn = false,
  count,
  children,
}: SettingsGroupProps) {
  const titleId = useId();
  const hasAside = status !== undefined || actions !== undefined;
  const hasHeader = title !== undefined || description !== undefined || hasAside;

  return (
    <section
      id={anchor}
      tabIndex={-1}
      aria-labelledby={title === undefined ? undefined : titleId}
      aria-label={label}
      className={cn(
        "flex scroll-mt-6 flex-col rounded-lg ring-ring/60 ring-offset-4 ring-offset-background transition-shadow outline-none focus-visible:ring-2 data-[highlighted]:ring-2",
        drawn ? "gap-2 lg:gap-3" : "gap-3.5",
      )}
    >
      {hasHeader ? (
        <div
          className={cn(
            "flex flex-wrap justify-between gap-x-4 gap-y-2",
            drawn ? "min-h-6 items-center lg:min-h-9" : "items-start",
          )}
        >
          <div className="min-w-0">
            {title === undefined ? null : (
              <h2
                id={titleId}
                className={cn(
                  "font-semibold",
                  drawn
                    ? "text-small text-muted-foreground lg:text-subsection lg:text-foreground"
                    : "text-base",
                )}
              >
                {title}
                {count === undefined ? null : (
                  <>
                    {" "}
                    <span className="ml-1 font-medium text-muted-foreground max-lg:hidden">
                      {count}
                    </span>
                  </>
                )}
              </h2>
            )}
            {description === undefined ? null : drawn ? (
              <div className="text-small text-muted-foreground">{description}</div>
            ) : (
              <div className="mt-0.75 text-[13px] text-muted-foreground">{description}</div>
            )}
          </div>
          {hasAside ? (
            <div className="flex max-w-full flex-wrap items-center gap-x-3 gap-y-2">
              {status}
              {actions}
            </div>
          ) : null}
        </div>
      ) : null}
      {advanced ? <AdvancedBody anchor={anchor}>{children}</AdvancedBody> : children}
    </section>
  );
}

function AdvancedBody({ anchor, children }: { anchor: string; children: ReactNode }) {
  const [open, setOpen] = useOpenOnAnchor(anchor);

  return (
    <Collapsible open={open} onOpenChange={setOpen}>
      <CollapsibleTrigger asChild>
        <Button variant="ghost" size="sm" className="group -ml-2.5 text-muted-foreground">
          <ChevronRight
            aria-hidden
            className="transition-transform group-data-[state=open]:rotate-90 motion-reduce:transition-none"
          />
          Advanced
        </Button>
      </CollapsibleTrigger>
      <CollapsibleContent className="pt-3.5">{children}</CollapsibleContent>
    </Collapsible>
  );
}
