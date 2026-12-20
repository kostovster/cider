import { useContext } from "react";
import { Search } from "lucide-react";

import { PhoneSearchContext } from "@/components/primitives/phone-search-context";
import { cn } from "@/lib/utils";

export const PHONE_ICON_BUTTON =
  "grid size-11 shrink-0 place-items-center rounded-full text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none";

/** Renders nothing outside a `PhoneSearchContext` provider. */
export function PhoneSearchButton({ className }: { className?: string }) {
  const openSearch = useContext(PhoneSearchContext);
  if (openSearch === null) {
    return null;
  }
  return (
    <button
      type="button"
      aria-label="Open search"
      onClick={openSearch}
      className={cn(PHONE_ICON_BUTTON, className)}
    >
      <Search className="size-5.5" aria-hidden />
    </button>
  );
}
