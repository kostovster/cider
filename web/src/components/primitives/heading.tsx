/**
 * Leveled semantic h1–h4 on the type scale: page-title, section, subsection
 * and body. The consumer's className is merged last, so a caller can override.
 */
import { cn } from "@/lib/utils";

export type HeadingLevel = 1 | 2 | 3 | 4;

export interface HeadingProps {
  level: HeadingLevel;
  children: React.ReactNode;
  className?: string;
}

// Scale steps reference the named @theme type-scale tokens (size + line-height
// + tracking baked into each `text-*` utility); color is inherited.
const SCALE: Record<HeadingLevel, string> = {
  1: "text-page-title font-semibold",
  2: "text-section font-semibold",
  3: "text-subsection font-semibold",
  4: "text-body font-semibold",
};

export function Heading({ level, children, className }: HeadingProps) {
  const Tag = `h${level}` as const;
  return <Tag className={cn(SCALE[level], className)}>{children}</Tag>;
}
