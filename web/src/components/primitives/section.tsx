/**
 * A content band: a banded section heading (a top separator rule with the
 * 15px/600 band label) and an optional right-aligned action, over its body; a
 * strip of bands reads as one calm column. The band rule is the default DS look;
 * `flush` drops it for a section that opens a stack or sits inside its own card,
 * where the leading rule would be redundant.
 */
import { cn } from "@/lib/utils";

export interface SectionProps {
  title: React.ReactNode;
  action?: React.ReactNode;
  children: React.ReactNode;
  flush?: boolean;
  className?: string;
}

export function Section({ title, action, children, flush = false, className }: SectionProps) {
  return (
    <section className={cn("flex flex-col gap-4", className)}>
      <div
        className={cn(
          "flex flex-wrap items-center justify-between gap-x-4 gap-y-2",
          !flush && "mt-7 border-t border-border pt-5",
        )}
      >
        <h2 className="text-[15px] font-semibold">{title}</h2>
        {action ? <div className="flex shrink-0 items-center gap-2">{action}</div> : null}
      </div>
      {children}
    </section>
  );
}
