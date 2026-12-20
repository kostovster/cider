import type { ReactNode } from "react";

import { cn } from "@/lib/utils";

/**
 * The centred column a screen lays its bands in, inside the shell's gutters: a
 * readable width in the phone layout, at most 1144 px beside the sidebar.
 */
export function ContentContainer({
  children,
  className,
}: {
  children: ReactNode;
  className?: string;
}) {
  return <div className={cn("mx-auto w-full max-w-3xl lg:max-w-286", className)}>{children}</div>;
}
