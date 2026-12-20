import { useMediaQuery } from "@/hooks/useMediaQuery";

/** Which drawn layout a screen renders: the sidebar one from `lg`, else the phone one. */
export type Layout = "desktop" | "phone";

// The `lg` breakpoint (1024 px) where the sidebar layout starts.
const LG_UP = "(min-width: 1024px)";

/** The `xl` breakpoint (1280 px), below which a list table's lesser columns give way. */
export const XL_UP = "(min-width: 1280px)";

export function useLayout(): Layout {
  return useMediaQuery(LG_UP) ? "desktop" : "phone";
}
