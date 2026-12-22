import { Play } from "lucide-react";

import { OPEN_IN_PLEX, plexAnchor, type PlexListing } from "@/lib/plexLink";
import type { TitleKind } from "@/lib/titlePath";
import { HEADER_ACTION, PHONE_HEADER_ICON } from "@/components/blocks/detail-header";
import { Button } from "@/components/ui/button";

/**
 * Opens a title in Plex from its page's header, beside what else the header offers: its words
 * from `lg`, an icon button named by them below. Nothing while Plex does not list the title.
 */
export function PlexHeaderButton({
  phone,
  kind,
  listing,
}: {
  phone: boolean;
  kind: TitleKind;
  listing: PlexListing | null;
}) {
  const label = OPEN_IN_PLEX[kind];
  return listing === null ? null : (
    <Button
      asChild
      variant="outline"
      {...(phone
        ? { size: "icon", className: PHONE_HEADER_ICON, "aria-label": label }
        : { className: HEADER_ACTION })}
    >
      <a {...plexAnchor(listing, navigator)}>
        <Play />
        {phone ? null : label}
      </a>
    </Button>
  );
}
