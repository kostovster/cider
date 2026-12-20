import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Plus } from "lucide-react";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { queries } from "@/lib/queries";
import { QualityProfilesGroup } from "@/routes/admin/settings/groups/QualityProfilesGroup";
import { MetadataProfileDialog } from "@/routes/admin/settings/quality/MetadataProfileDialog";
import { MetadataProfilesGroup } from "@/routes/admin/settings/quality/MetadataProfilesGroup";
import { QualityProfileDialog } from "@/routes/admin/settings/quality/QualityProfileDialog";

/** Settings › Quality: the quality profiles, then the album types (the music metadata profiles). */
export function Quality() {
  return (
    <div className="flex flex-col gap-6 lg:gap-8">
      <QualityProfilesGroup />
      <MetadataProfilesGroup />
    </div>
  );
}

/** The phone page's "+": a menu adding a quality profile or an album type. */
export function QualityPhoneAdd() {
  const [adding, setAdding] = useState<"quality" | "metadata" | null>(null);
  const profiles = useQuery(queries.qualityProfiles()).data ?? [];
  return (
    <>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            variant="ghost"
            size="icon"
            className="size-11 text-link"
            aria-label="Add profile"
          >
            <Plus aria-hidden className="size-6" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem onSelect={() => setAdding("quality")}>Quality profile</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => setAdding("metadata")}>Album type</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      {adding === "quality" ? (
        <QualityProfileDialog editing={null} profiles={profiles} onClose={() => setAdding(null)} />
      ) : null}
      {adding === "metadata" ? (
        <MetadataProfileDialog editing={null} onClose={() => setAdding(null)} />
      ) : null}
    </>
  );
}
