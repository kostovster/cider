/**
 * Leveled semantic h2–h4 on the type scale: section, subsection and body. The
 * consumer's className is merged last, so a caller can override. A page's `h1`
 * is its `PageTitle`.
 */
import { cn } from "@/lib/utils";

export type HeadingLevel = 2 | 3 | 4;

export interface HeadingProps {
  level: HeadingLevel;
  children: React.ReactNode;
  className?: string;
}

// Scale steps reference the named @theme type-scale tokens (size + line-height
// + tracking baked into each `text-*` utility); color is inherited.
const SCALE: Record<HeadingLevel, string> = {
  2: "text-section font-semibold",
  3: "text-subsection font-semibold",
  4: "text-body font-semibold",
};

export function Heading({ level, children, className }: HeadingProps) {
  const Tag = `h${level}` as const;
  return <Tag className={cn(SCALE[level], className)}>{children}</Tag>;
}
