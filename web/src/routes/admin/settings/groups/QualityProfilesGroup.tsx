import { useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Plus } from "lucide-react";

import { queries } from "@/lib/queries";
import { QueryBand } from "@/components/blocks/query-band";
import { SettingsGroup } from "@/components/blocks/settings-group";
import { DESKTOP_ROW_ACTION } from "@/components/primitives/row-action";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useLayout } from "@/hooks/useLayout";
import { QualityProfileDialog } from "@/routes/admin/settings/quality/QualityProfileDialog";
import { QualityProfileList } from "@/routes/admin/settings/quality/QualityProfileList";

/** Settings › Quality › Profiles: the profile rows and, from `lg`, Add profile. */
export function QualityProfilesGroup() {
  const layout = useLayout();
  const [creating, setCreating] = useState(false);
  const afterDelete = useRef<HTMLDivElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const list = useQuery(queries.qualityProfiles());
  const profiles = list.data ?? [];

  return (
    <SettingsGroup
      anchor="quality-profiles"
      title="Profiles"
      drawn
      {...(list.data ? { count: list.data.length } : {})}
      {...(layout === "desktop"
        ? {
            actions: (
              <Button
                ref={addButton}
                variant="outline"
                className={DESKTOP_ROW_ACTION}
                onClick={() => setCreating(true)}
              >
                <Plus aria-hidden />
                Add profile
              </Button>
            ),
          }
        : {})}
    >
      <div ref={afterDelete} tabIndex={-1} className="outline-none">
        <QueryBand
          query={list}
          loading={<Skeleton aria-hidden className="h-54 w-full rounded-lg" />}
          title="Couldn't load quality profiles"
          fallbackMessage="Failed to load quality profiles."
        >
          {(loaded) =>
            loaded.length === 0 ? (
              <p className="text-small text-muted-foreground">No quality profiles.</p>
            ) : (
              <QualityProfileList
                profiles={loaded}
                focusAfterDelete={layout === "desktop" ? addButton : afterDelete}
              />
            )
          }
        </QueryBand>
      </div>
      {creating ? (
        <QualityProfileDialog
          editing={null}
          profiles={profiles}
          onClose={() => setCreating(false)}
        />
      ) : null}
    </SettingsGroup>
  );
}
