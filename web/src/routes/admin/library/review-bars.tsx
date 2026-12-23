import { ChevronLeft, ChevronRight, X } from "lucide-react";
import { Link } from "react-router";

import { useBackTo } from "@/hooks/useBackTo";
import { cn } from "@/lib/utils";
import { PageTitle } from "@/components/primitives/page-title";
import { Button } from "@/components/ui/button";
import { DESKTOP_BUTTON } from "@/routes/admin/library/review-classes";
import type { Neighbours } from "@/routes/admin/library/review-selection";
import { PHONE_BLEED } from "@/routes/admin/shell/gutter";

/** Where the review screen's way back leads. */
export const HOME_PATH = "/admin";

function Kbd({ children, primary = false }: { children: string; primary?: boolean }) {
  return (
    <kbd
      className={cn(
        "rounded-[4px] border px-1 font-mono text-caption font-medium",
        primary
          ? "border-primary-foreground/35 text-primary-foreground"
          : "border-input text-muted-foreground",
      )}
    >
      {children}
    </kbd>
  );
}

interface BarProps {
  reason: string | null;
  pending: boolean;
  onSkip: () => void;
  onAdopt: () => void;
}

/** The phone's sticky Skip and Adopt; a `reason` turns Adopt off and stands above them. */
export function PhoneActionBar({ reason, pending, onSkip, onAdopt }: BarProps) {
  return (
    <div
      data-slot="action-bar"
      data-reason={reason === null ? undefined : ""}
      className={cn(
        PHONE_BLEED,
        "sticky bottom-0 z-10 mt-6 border-t border-border bg-sidebar pr-(--inset-right) pb-[max(8px,var(--inset-bottom))] pl-(--inset-left)",
      )}
    >
      {reason !== null ? (
        <p className="flex h-(--action-bar-reason-height) items-end justify-end px-4 text-small text-muted-foreground">
          {reason}
        </p>
      ) : null}
      <div className="flex h-(--action-bar-height) items-end gap-2 px-4">
        <Button
          variant="outline"
          onClick={onSkip}
          disabled={pending}
          className="h-11 flex-1 text-body-m"
        >
          Skip
        </Button>
        <Button
          onClick={onAdopt}
          disabled={reason !== null || pending}
          className="h-11 flex-1 text-body-m"
        >
          Adopt
        </Button>
      </div>
    </div>
  );
}

/** The desktop pane's Previous, Next, Skip and Adopt; a `reason` turns Adopt off and stands beside it. */
export function DesktopFooter({
  neighbours,
  reason,
  pending,
  onSkip,
  onAdopt,
}: BarProps & { neighbours: Neighbours }) {
  return (
    <div className="flex flex-wrap items-center gap-2 border-t border-border px-6 py-3">
      <Button
        variant="outline"
        onClick={neighbours.previous ?? undefined}
        disabled={neighbours.previous === null}
        className={DESKTOP_BUTTON}
      >
        <ChevronLeft aria-hidden />
        Previous <Kbd>K</Kbd>
      </Button>
      <Button
        variant="outline"
        onClick={neighbours.next ?? undefined}
        disabled={neighbours.next === null}
        className={DESKTOP_BUTTON}
      >
        Next <Kbd>J</Kbd>
      </Button>
      {/* Skip and Adopt stay together at the end, wrapping as one when the pane is narrow. */}
      <div className="ml-auto flex items-center gap-2">
        {reason !== null ? (
          <span className="text-small text-muted-foreground">{reason}</span>
        ) : null}
        <Button variant="outline" onClick={onSkip} disabled={pending} className={DESKTOP_BUTTON}>
          Skip <Kbd>S</Kbd>
        </Button>
        <Button onClick={onAdopt} disabled={reason !== null || pending} className={DESKTOP_BUTTON}>
          Adopt <Kbd primary>A</Kbd>
        </Button>
      </div>
    </div>
  );
}

/** The phone's top bar: Close to Home, the title, and Previous and Next while a folder shows. */
export function PhoneTaskBar({
  title,
  neighbours,
}: {
  title: string;
  neighbours: Neighbours | null;
}) {
  const step = "grid size-11 place-items-center rounded-full disabled:opacity-40";
  const goBack = useBackTo(HOME_PATH);
  return (
    <div
      className={cn(
        PHONE_BLEED,
        "sticky top-0 z-10 -mt-2 flex h-14 items-center border-b border-border bg-background px-1",
      )}
    >
      <Link
        to={HOME_PATH}
        onClick={goBack}
        aria-label="Close"
        className="grid size-11 place-items-center"
      >
        <X className="size-5.5" aria-hidden />
      </Link>
      {neighbours ? (
        <p className="flex-1 text-center text-body-m font-semibold">{title}</p>
      ) : (
        <PageTitle className="flex-1 text-center text-body-m">{title}</PageTitle>
      )}
      {neighbours ? (
        <>
          <button
            type="button"
            aria-label="Previous"
            className={step}
            onClick={neighbours.previous ?? undefined}
            disabled={neighbours.previous === null}
          >
            <ChevronLeft className="size-5.5" aria-hidden />
          </button>
          <button
            type="button"
            aria-label="Next"
            className={step}
            onClick={neighbours.next ?? undefined}
            disabled={neighbours.next === null}
          >
            <ChevronRight className="size-5.5" aria-hidden />
          </button>
        </>
      ) : null}
    </div>
  );
}
